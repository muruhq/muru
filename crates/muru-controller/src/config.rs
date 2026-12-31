//! Declarative configuration (design specification section 10.4): the
//! plan a document implies against desired state, which the API carries
//! out, and the export of desired state as a document that applies back
//! without changes.
//!
//! This covers applications, releases, virtual hosts, routes and HTTP
//! upstreams.
//! Listeners and limits belong to the daemon's own file and are reported,
//! not applied.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use muru_config::{
    App as AppTable, ClientClass, Document, Group as GroupTable, Host as VirtualHost,
    Mount as MountTable, Overlay, RateLimit, Release as ReleaseTable, Route as RouteTable,
    ScalingMode, Upstream as UpstreamTable,
};
use muru_proto::admin::v1 as pb;

use crate::model::{
    EnvSpec, GroupSpec, HttpServerSpec, MountSpec, ReleaseSpec, ScalingSpec, StaticSpec, valid_name,
};
use crate::store::{Store, StoreError, Writes};

/// What an apply does to one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Record a new application.
    CreateApp {
        /// The application.
        app: String,
    },
    /// Set the user, group and umask an application's processes run
    /// with (section 10.9).
    SetAppIdentity {
        /// The application.
        app: String,
        /// The user, or none for the daemon's.
        user: Option<String>,
        /// The group, or none for the user's primary group.
        group: Option<String>,
        /// The umask, in octal, or none for the daemon's.
        umask: Option<String>,
    },
    /// Set the priority by which the node's budget admits the
    /// application's scale-ups (section 7.4).
    SetAppPriority {
        /// The application.
        app: String,
        /// The priority, 0 by default.
        priority: i32,
    },
    /// Set where the application's data directory and its parts are
    /// (issue 849), for the releases started after it.
    SetAppData {
        /// The application.
        app: String,
        /// The data directory, or none for `STATE/data/APP`.
        data_dir: Option<String>,
        /// The media part, or none for `media` in the data directory.
        media_dir: Option<String>,
        /// The uploads part, or none for `uploads` in the data directory.
        uploads_dir: Option<String>,
    },
    /// Set where the application's named places are (issue 1030), for
    /// the releases started after it.
    SetAppPlaces {
        /// The application.
        app: String,
        /// The bindings, each an absolute path or a place reference;
        /// empty for none.
        places: BTreeMap<String, muru_config::places::Binding>,
    },
    /// Set the values of the application's named values (issue 1042),
    /// for the processes started after it.
    SetAppVars {
        /// The application.
        app: String,
        /// The values, each as written; empty for none.
        vars: BTreeMap<String, String>,
    },
    /// Set the application's own access log choice (section 11.2).
    SetAppAccessLog {
        /// The application.
        app: String,
        /// The choice, empty for the `[logs]` table's.
        access_log: crate::model::AccessLogSpec,
    },
    /// Set the application's own release settings (issue 899), which
    /// the releases deployed after the apply take.
    SetAppSettings {
        /// The application.
        app: String,
        /// The settings, empty for none.
        settings: Box<crate::app_settings::AppSettings>,
    },
    /// Create a release with this spec and, as `added` says, move
    /// traffic to it, start it held, or leave it stopped.
    Deploy {
        /// The application.
        app: String,
        /// The declared release id.
        id: String,
        /// The resolved spec, boxed to keep the actions small.
        spec: Box<ReleaseSpec>,
        /// What becomes of it.
        added: Added,
    },
    /// Move all of the application's traffic to a release the daemon has
    /// and drain the one that served, as `serving` names it (section
    /// 9.2).
    Promote {
        /// The application.
        app: String,
        /// The release.
        id: String,
    },
    /// Drain the release if it runs, then drop its record (prune).
    RemoveRelease {
        /// The application.
        app: String,
        /// The release.
        id: String,
    },
    /// Drop an application whose releases are gone (prune).
    RemoveApp {
        /// The application.
        app: String,
    },
    /// Create or replace a virtual host.
    PutHost {
        /// The host's name.
        name: String,
        /// Its definition.
        host: Box<VirtualHost>,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Drop a virtual host and its routes (prune).
    RemoveHost {
        /// The host's name.
        name: String,
    },
    /// Create or replace a route.
    PutRoute {
        /// The route.
        route: Box<RouteTable>,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Drop a route (prune).
    RemoveRoute {
        /// The host.
        host: String,
        /// The route's key: its path prefix, and the client classes it
        /// is for.
        path: String,
    },
    /// Create or replace an HTTP upstream (section 4.13).
    PutUpstream {
        /// The upstream's name.
        name: String,
        /// Its definition.
        upstream: Box<UpstreamTable>,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Create or replace a service (section 9.17).
    PutService {
        /// Its name.
        name: String,
        /// Its definition.
        service: Box<muru_config::Service>,
        /// Whether it is new.
        new: bool,
    },
    /// Remove a service, with `--prune`: its instances are stopped.
    RemoveService {
        /// Its name.
        name: String,
    },
    /// Drop an HTTP upstream (prune).
    RemoveUpstream {
        /// The upstream's name.
        name: String,
    },
    /// Create or replace an overlay (section 9.10).
    PutOverlay {
        /// The overlay's name.
        name: String,
        /// Its declaration.
        overlay: Box<Overlay>,
        /// Whether it is new rather than changed.
        new: bool,
        /// What the change clears of what held the overlay back, a skip
        /// above all, so its next window judges it again (issue 755).
        cleared: Option<&'static str>,
    },
    /// Drop an overlay, ending it if it is active (prune).
    RemoveOverlay {
        /// The overlay's name.
        name: String,
    },
    /// Create or replace a named condition (section 9.10).
    PutCondition {
        /// The condition's name.
        name: String,
        /// Its declaration.
        condition: Box<muru_config::Condition>,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Drop a named condition (prune).
    RemoveCondition {
        /// The condition's name.
        name: String,
    },
    /// Create or replace a client class (section 4.14).
    PutClientClass {
        /// Its rule.
        class: Box<ClientClass>,
        /// Where its rule is tried among the applied ones.
        position: i64,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Drop a client class (prune).
    RemoveClientClass {
        /// The class's name.
        name: String,
    },
    /// Create or replace a request filter (section 11.2).
    PutRequestFilter {
        /// Its table.
        filter: Box<muru_config::RequestFilter>,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Drop a request filter (prune).
    RemoveRequestFilter {
        /// The filter's name.
        name: String,
    },
    /// Create or replace a rate limit (section 4.15).
    PutRateLimit {
        /// The limit's name.
        name: String,
        /// Its table.
        limit: Box<RateLimit>,
        /// Whether it is new rather than changed.
        new: bool,
    },
    /// Drop a rate limit (prune).
    RemoveRateLimit {
        /// The limit's name.
        name: String,
    },
}

/// What becomes of a release an apply adds (section 10.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// It takes the application's traffic: `serving` names it, or it is
    /// the one release the apply adds.
    Serving,
    /// Started with traffic left where it is: `--hold`, or a route's
    /// traffic or an overlay in the same files names it.
    Held,
    /// Recorded and not started, for a later rollout, promotion or route
    /// split to start.
    Stopped,
}

impl Added {
    /// The word the plan shows.
    pub fn as_str(self) -> &'static str {
        match self {
            Added::Serving => "serving",
            Added::Held => "held",
            Added::Stopped => "stopped",
        }
    }
}

impl Action {
    /// The action's name as the report shows it.
    pub fn name(&self) -> &'static str {
        match self {
            Action::CreateApp { .. } => "create-app",
            Action::SetAppIdentity { .. } => "set-identity",
            Action::SetAppPriority { .. } => "set-priority",
            Action::SetAppData { .. } => "set-data",
            Action::SetAppPlaces { .. } => "set-places",
            Action::SetAppVars { .. } => "set-vars",
            Action::SetAppAccessLog { .. } => "set-access-log",
            Action::SetAppSettings { .. } => "set-settings",
            Action::Deploy { .. } => "deploy",
            Action::Promote { .. } => "promote",
            Action::RemoveRelease { .. } => "remove-release",
            Action::RemoveApp { .. } => "remove-app",
            Action::PutHost { new: true, .. } => "create-host",
            Action::PutHost { new: false, .. } => "update-host",
            Action::RemoveHost { .. } => "remove-host",
            Action::PutRoute { new: true, .. } => "create-route",
            Action::PutRoute { new: false, .. } => "update-route",
            Action::RemoveRoute { .. } => "remove-route",
            Action::PutUpstream { new: true, .. } => "create-upstream",
            Action::PutUpstream { new: false, .. } => "update-upstream",
            Action::RemoveUpstream { .. } => "remove-upstream",
            Action::PutService { new: true, .. } => "create-service",
            Action::PutService { new: false, .. } => "update-service",
            Action::RemoveService { .. } => "remove-service",
            Action::PutOverlay { new: true, .. } => "create-overlay",
            Action::PutOverlay { new: false, .. } => "update-overlay",
            Action::RemoveOverlay { .. } => "remove-overlay",
            Action::PutCondition { new: true, .. } => "create-condition",
            Action::PutCondition { new: false, .. } => "update-condition",
            Action::RemoveCondition { .. } => "remove-condition",
            Action::PutClientClass { new: true, .. } => "create-client-class",
            Action::PutClientClass { new: false, .. } => "update-client-class",
            Action::RemoveClientClass { .. } => "remove-client-class",
            Action::PutRequestFilter { new: true, .. } => "create-request-filter",
            Action::PutRequestFilter { new: false, .. } => "update-request-filter",
            Action::RemoveRequestFilter { .. } => "remove-request-filter",
            Action::PutRateLimit { new: true, .. } => "create-rate-limit",
            Action::PutRateLimit { new: false, .. } => "update-rate-limit",
            Action::RemoveRateLimit { .. } => "remove-rate-limit",
        }
    }

    /// The phase of an apply that carries out the action (section
    /// 10.10).
    pub fn phase(&self) -> Phase {
        match self {
            Action::CreateApp { .. }
            | Action::SetAppIdentity { .. }
            | Action::SetAppPriority { .. }
            | Action::SetAppData { .. }
            | Action::SetAppPlaces { .. }
            | Action::SetAppVars { .. }
            | Action::Deploy { .. } => Phase::Prepare,
            Action::RemoveRelease { .. } | Action::RemoveApp { .. } => Phase::Finish,
            _ => Phase::Commit,
        }
    }

    /// The release the action makes serve, as (app, release): a deploy
    /// of the release that serves, or a promotion.
    pub fn serves(&self) -> Option<(&str, &str)> {
        match self {
            Action::Deploy {
                app,
                id,
                added: Added::Serving,
                ..
            }
            | Action::Promote { app, id } => Some((app, id)),
            _ => None,
        }
    }
}

/// The phases of an apply (section 10.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Before anything points at the releases: the applications, the
    /// identity and priority their processes start with, and the
    /// releases, recorded and started held or left stopped.
    Prepare,
    /// One transaction, then one snapshot: the hosts, routes, upstreams,
    /// overlays, client classes, rate limits and access logs, and the
    /// releases that serve.
    Commit,
    /// After the snapshot: the releases and applications `--prune`
    /// removes, drained first.
    Finish,
}

/// One change of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// What happens.
    pub action: Action,
    /// What the release runs, or why the object goes.
    pub detail: String,
}

impl Change {
    /// The subject as the API names it: app, app@release, host NAME, or
    /// route HOST PATH.
    pub fn subject(&self) -> String {
        match &self.action {
            Action::CreateApp { app }
            | Action::RemoveApp { app }
            | Action::SetAppIdentity { app, .. }
            | Action::SetAppPriority { app, .. }
            | Action::SetAppData { app, .. }
            | Action::SetAppPlaces { app, .. }
            | Action::SetAppVars { app, .. }
            | Action::SetAppAccessLog { app, .. }
            | Action::SetAppSettings { app, .. } => app.clone(),
            Action::Deploy { app, id, .. }
            | Action::Promote { app, id }
            | Action::RemoveRelease { app, id } => {
                format!("{app}@{id}")
            }
            Action::PutHost { name, .. } | Action::RemoveHost { name } => format!("host {name}"),
            Action::PutRoute { route, .. } => format!("route {} {}", route.host, route.key()),
            Action::RemoveRoute { host, path } => format!("route {host} {path}"),
            Action::PutUpstream { name, .. } | Action::RemoveUpstream { name } => {
                format!("upstream {name}")
            }
            Action::PutService { name, .. } | Action::RemoveService { name } => {
                format!("service {name}")
            }
            Action::PutOverlay { name, .. } | Action::RemoveOverlay { name } => {
                format!("overlay {name}")
            }
            Action::PutCondition { name, .. } | Action::RemoveCondition { name } => {
                format!("condition {name}")
            }
            Action::PutClientClass { class, .. } => format!("client_class {}", class.name),
            Action::RemoveClientClass { name } => format!("client_class {name}"),
            Action::PutRequestFilter { filter, .. } => format!("request_filter {}", filter.name),
            Action::RemoveRequestFilter { name } => format!("request_filter {name}"),
            Action::PutRateLimit { name, .. } | Action::RemoveRateLimit { name } => {
                format!("rate_limit {name}")
            }
        }
    }
}

/// What a document would change, or why it cannot be applied.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Validation failures; with any, nothing is applied.
    pub errors: Vec<String>,
    /// What the daemon takes no action on, and what the apply replaces
    /// that another file declared: an object of `default` whose last
    /// apply was of another file (ADR 0123).
    pub warnings: Vec<String>,
    /// The changes, in the order they are carried out.
    pub changes: Vec<Change>,
    /// Releases, hosts and routes already recorded as declared.
    pub unchanged: u32,
    /// The releases the document declares, by application, which `release
    /// prune` leaves unless forced (section 9.1).
    pub declared: Vec<(String, Vec<String>)>,
    /// The deployment of each object the files declare (ADR 0080), which
    /// is recorded once the apply has been carried out.
    pub owners: crate::deployments::Owners,
    /// The file that declares each object of `default` (ADR 0123), which
    /// is recorded with the owners.
    pub files: BTreeMap<(crate::deployments::Kind, String), String>,
    /// What the apply does besides its changes, said in its report: an
    /// object that moves from `default` to a named deployment.
    pub notes: Vec<String>,
    /// The removals a prune leaves for later: a release the files do not
    /// declare that serves or that a rollback restores (ADR 0082). An
    /// apply does not carry them out, and a diff shows them, since the
    /// daemon holds what the files do not.
    pub deferred: Vec<Change>,
}

/// The refusal for making `app` serve while other applications do and no
/// host is declared to choose between them (section 4.3), or none.
/// Where every listener answers the automatic names (`local_names`),
/// each application is reached at its own and nothing is refused.
pub fn second_app_refusal(store: &Store, app: &str, local_names: bool) -> Option<String> {
    if local_names || !store.hosts().unwrap_or_default().is_empty() {
        return None;
    }

    let serving = serving_apps(store);

    if serving.is_empty() || serving.contains(app) {
        return None;
    }

    let mut all = serving;
    all.insert(app.to_owned());
    Some(no_host_refusal(&all, Some(app)))
}

/// The applications with a serving release.
fn serving_apps(store: &Store) -> BTreeSet<String> {
    store
        .apps()
        .unwrap_or_default()
        .into_iter()
        .filter(|app| app.current.is_some())
        .map(|app| app.name)
        .collect()
}

/// Section 4.3: the refusal for an apply that would leave several
/// applications serving with no host declared and is what brings that
/// about, whether by serving another application or removing the last
/// host; one that leaves such a state as it found it is not refused.
fn apply_no_host_refusal(store: &Store, changes: &[Change], local_names: bool) -> Option<String> {
    if local_names {
        return None;
    }

    let before = serving_apps(store);
    let hosts_before: BTreeSet<String> = store
        .hosts()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let mut hosts = hosts_before.clone();
    let mut serving = before.clone();

    for change in changes {
        match &change.action {
            Action::PutHost { name, .. } => {
                hosts.insert(name.clone());
            }
            Action::RemoveHost { name } => {
                hosts.remove(name);
            }
            Action::RemoveApp { app } => {
                serving.remove(app);
            }
            _ => {}
        }

        if let Some((app, _)) = change.action.serves() {
            serving.insert(app.to_owned());
        }
    }

    let worse = !hosts_before.is_empty() || !serving.is_subset(&before);

    (hosts.is_empty() && serving.len() > 1 && worse).then(|| {
        let added = serving.difference(&before).next().cloned();
        no_host_refusal(&serving, added.as_deref())
    })
}

/// The refusal's words: why, what to do, and a host and a route for each
/// application, ready to paste.
fn no_host_refusal(apps: &BTreeSet<String>, added: Option<&str>) -> String {
    let names: Vec<&str> = apps.iter().map(String::as_str).collect();

    let listed = match names.split_last() {
        Some((last, first)) if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => names.join(""),
    };

    let others: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| Some(*name) != added)
        .collect();

    let why = match added {
        Some(added) if others.len() == 1 => format!(
            "refused: with no hosts declared, every request goes to {}; declare hosts and routes \
             for {listed} before {added} serves, or deploy {added} with --hold",
            others[0]
        ),
        Some(added) => format!(
            "refused: with no hosts declared, only one application can serve; declare hosts and \
             routes for {listed} before {added} serves, or deploy {added} with --hold"
        ),
        None => format!(
            "refused: {listed} would serve with no hosts declared to choose between them; declare \
             hosts and routes for them"
        ),
    };

    let example: Vec<String> = names
        .iter()
        .map(|name| {
            format!(
                "[host.{name}]\nnames = [\"{name}.example.com\"]\n\n[[route]]\nhost = \"{name}\"\napp = \"{name}\"\n"
            )
        })
        .collect();

    format!("{why}\n\n{}", example.join("\n"))
}

/// Why `muructl deploy` does not take the file beside the source as it
/// is (issue 1200): the file may hold the `deployment` key and the table
/// of the application being deployed, with no release of its own, and
/// nothing else. Each line says what is refused and what to use.
pub fn deploy_file_refusals(document: &Document, app: &str, file: &str) -> Vec<String> {
    let mut refusals = Vec::new();

    for table in document.daemon_tables() {
        refusals.push(format!(
            "{file}: {table} is part of the daemon's own configuration: put it in the daemon's \
             configuration file and run muructl daemon reload"
        ));
    }

    for (name, table) in &document.app {
        if name != app {
            refusals.push(format!(
                "{file}: [app.{name}] is the table of another application than {app}, the one \
                 being deployed: muructl deploy reads the table of its own application alone; \
                 deploy {name} from its own project, or apply the file with muructl apply -f"
            ));
            continue;
        }

        if !table.release.is_empty() || table.serving.is_some() {
            refusals.push(format!(
                "{file}: [app.{name}] declares releases ({}): muructl deploy makes its own \
                 release, and an apply of the file with --prune would remove every release a \
                 deploy made, since the file does not declare them; apply the file with muructl \
                 apply -f, or take the release tables out of it",
                if table.release.is_empty() {
                    "its serving key".to_owned()
                } else {
                    table
                        .release
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ));
        }
    }

    let others = [
        ("hosts ([host.NAME])", !document.host.is_empty()),
        ("routes ([[route]])", !document.route.is_empty()),
        ("upstreams ([upstream.NAME])", !document.upstream.is_empty()),
        ("services ([service.NAME])", !document.service.is_empty()),
        ("overlays ([overlay.NAME])", !document.overlay.is_empty()),
        (
            "client classes ([[client_class]])",
            !document.client_class.is_empty(),
        ),
        (
            "request filters ([[request_filter]])",
            !document.request_filter.is_empty(),
        ),
        (
            "rate limits ([rate_limit.NAME])",
            !document.rate_limit.is_empty(),
        ),
        (
            "conditions ([condition.NAME])",
            !document.condition.is_empty(),
        ),
    ];

    for (what, _) in others.iter().filter(|(_, present)| *present) {
        refusals.push(format!(
            "{file}: {what} are not read by muructl deploy, which could not say when to remove \
             them: apply the file with muructl apply -f, or keep them in a file of their own"
        ));
    }

    refusals
}

/// The application's record as the changes of a plan would leave it
/// (issue 1200), for a deploy's dry run to resolve the release against
/// what its file binds and sets before anything is written.
pub fn app_after(
    stored: Option<crate::model::App>,
    name: &str,
    changes: &[Change],
) -> crate::model::App {
    let mut record = stored.unwrap_or_else(|| crate::model::App {
        name: name.to_owned(),
        current: None,
        previous: None,
        serving_origin: None,
        created_unix_ms: 0,
        resource_version: 0,
        user: None,
        group: None,
        umask: None,
        priority: 0,
        access_log: crate::model::AccessLogSpec::default(),
        data_dir: None,
        media_dir: None,
        uploads_dir: None,
        places: BTreeMap::new(),
        vars: BTreeMap::new(),
        settings: crate::app_settings::AppSettings::default(),
    });

    for change in changes {
        match &change.action {
            Action::SetAppIdentity {
                app,
                user,
                group,
                umask,
            } if app == name => {
                record.user.clone_from(user);
                record.group.clone_from(group);
                record.umask.clone_from(umask);
            }
            Action::SetAppPriority { app, priority } if app == name => {
                record.priority = *priority;
            }
            Action::SetAppData {
                app,
                data_dir,
                media_dir,
                uploads_dir,
            } if app == name => {
                record.data_dir.clone_from(data_dir);
                record.media_dir.clone_from(media_dir);
                record.uploads_dir.clone_from(uploads_dir);
            }
            Action::SetAppPlaces { app, places } if app == name => {
                record.places.clone_from(places);
            }
            Action::SetAppVars { app, vars } if app == name => record.vars.clone_from(vars),
            Action::SetAppAccessLog { app, access_log } if app == name => {
                record.access_log = access_log.clone();
            }
            Action::SetAppSettings { app, settings } if app == name => {
                record.settings = (**settings).clone();
            }
            _ => {}
        }
    }

    record
}

/// Compare a document with desired state. Creates and deploys come
/// first, application by application with releases in id order; hosts
/// and routes follow, then the promotions `serving` asks for, so a split
/// the same files write protects the releases it names; with `prune`,
/// removals of what the document does not contain come last. With
/// `hold`, every release the document adds is started held.
pub fn plan(
    store: &Store,
    document: &Document,
    prune: bool,
    hold: bool,
    defined: &Defined,
    provisioning: &crate::provision::Provisioning,
) -> Plan {
    // One document with no file to name is `default`'s, whatever it
    // declares, and a prune of it reaches `default`.

    let declared = match &document.deployment {
        None => crate::deployments::Declared::of_default(document.clone()),
        Some(_) => match crate::deployments::fold(
            vec![(document.clone(), String::new())],
            &crate::deployments::stored(store),
        ) {
            Ok(declared) => declared,
            Err(error) => {
                return Plan {
                    errors: vec![error],
                    ..Plan::default()
                };
            }
        },
    };

    let prune = if prune {
        crate::deployments::Prune::Default
    } else {
        crate::deployments::Prune::No
    };

    plan_declared(store, &declared, prune, hold, defined, provisioning)
}

/// Compare what the files of an apply declare with desired state, as
/// [`plan`] does for one document, with each object's deployment and a
/// prune that reaches the deployments the files name, or all of them
/// (ADR 0080).
pub fn plan_declared(
    store: &Store,
    declared: &crate::deployments::Declared,
    prune: crate::deployments::Prune,
    hold: bool,
    defined: &Defined,
    provisioning: &crate::provision::Provisioning,
) -> Plan {
    plan_declared_with(store, declared, prune, hold, defined, provisioning, &[])
}

/// A release a deploy is about to make, which the plan of the file the
/// deploy reads counts among the application's releases (issue 1200):
/// the application, the release's id and what it runs.
pub type Pending = (String, String, ReleaseSpec);

/// [`plan_declared`] with the releases about to be made beside what the
/// files declare: a place or a var a pending release declares may be
/// bound, and one it needs must be.
pub fn plan_declared_with(
    store: &Store,
    declared: &crate::deployments::Declared,
    prune: crate::deployments::Prune,
    hold: bool,
    defined: &Defined,
    provisioning: &crate::provision::Provisioning,
    pending: &[Pending],
) -> Plan {
    let document = &declared.document;
    let mut plan = Plan {
        owners: declared.owners.clone(),
        files: declared.files.clone(),
        ..Plan::default()
    };

    // ADR 0080: only its owner changes an object. One another named
    // deployment owns is refused, and one of `default`'s that a named
    // deployment declares moves to it, which is how a node run by command
    // moves to files.

    let owned = crate::deployments::stored(store);
    let there = crate::deployments::stored_objects(store);

    // ADR 0123: the deployment muructl deploy named for an application
    // holds it only until a file claims it, as `default` does.

    for ((kind, key), owner) in &declared.owners {
        match owned.get(&(*kind, key.clone())) {
            Some(other)
                if other != owner
                    && *kind == crate::deployments::Kind::App
                    && other == key
                    && store.deployed(key).unwrap_or(false) =>
            {
                plan.notes.push(format!(
                    "app {key} moves from the deployment {other} to {owner}"
                ));
            }
            Some(other) if other != owner => plan.errors.push(format!(
                "{} {key} belongs to the deployment {other}, and an apply of the deployment \
                 {owner} does not change it{}",
                kind.as_str(),
                if owner == crate::deployments::DEFAULT {
                    "; a file with no deployment key is default's unless it declares exactly \
                     one application, so give the file a deployment key"
                } else {
                    ""
                }
            )),
            None if owner != crate::deployments::DEFAULT
                && there.contains(&(*kind, key.clone())) =>
            {
                plan.notes.push(format!(
                    "{} {key} moves from the deployment default to {owner}",
                    kind.as_str()
                ));
            }
            _ => {}
        }
    }

    // ADR 0079: the daemon's own tables are no part of what an apply
    // changes, and one in an applied file is refused, where some were
    // skipped with a warning and others without a word.

    for table in document.daemon_tables() {
        plan.errors.push(format!(
            "{table} is part of the daemon's own configuration, which muructl apply does not \
             change: put it in the daemon's configuration file and run muructl daemon reload"
        ));
    }

    // Sections 4.14 and 4.15: the document's classes and limits come
    // first, so what follows may name them.

    plan_clients(store, document, defined, prune.any(), &mut plan);
    plan_filters(store, document, defined, &mut plan);
    let file_filters = &defined.filters;
    let file_conditions = &defined.conditions;
    let file_classes = &defined.client_classes;

    // What a prune reaches of the store, by its owner: what the
    // deployments the files name own, or with `all` everything. What it
    // does not reach stays, and may be named.

    let reach = |kind: crate::deployments::Kind, key: &str| {
        prune == crate::deployments::Prune::All
            || declared.named.contains(
                crate::deployments::owner_in(&owned, kind, key)
                    .map_or(crate::deployments::DEFAULT, String::as_str),
            )
    };
    let stays = |kind: crate::deployments::Kind, key: &str| !prune.any() || !reach(kind, key);
    let defined = &defined.with_applied(store, document, &stays);

    // ADR 0123: a limit acts before a request has an application, so a
    // class only applications define is none it can name. One that
    // nothing defines is taken, as it has been.

    for (name, limit) in &document.rate_limit {
        let scoped = unknown_classes(limit.matches.as_ref(), defined)
            .into_iter()
            .find(|class| defined.scoped_classes.contains_key(class));

        if let Some(class) = scoped {
            plan.errors.push(format!(
                "rate_limit {name}: {}",
                defined.no_class(&class, "a rate limit")
            ));
        }
    }

    let mut promotions = Vec::new();
    let route_apps: BTreeMap<String, String> = document
        .route
        .iter()
        .filter_map(|route| route.name.clone().map(|name| (name, route.app.clone())))
        .collect();
    let named: BTreeSet<(String, String)> = document
        .route
        .iter()
        .flat_map(traffic_releases)
        .chain(
            document
                .overlay
                .values()
                .flat_map(|overlay| overlay_releases(overlay, &route_apps)),
        )
        .collect();

    for (name, app) in &document.app {
        plan.declared
            .push((name.clone(), app.release.keys().cloned().collect()));
        let applying = Applying {
            prune: prune.any(),
            hold,
            services: defined.services,
            places: &defined.places,
            vars: &defined.vars,
            pending,
        };
        promotions.extend(plan_app(
            store,
            name,
            app,
            applying,
            &named,
            &mut plan,
            provisioning,
        ));

        // Section 4.14 (ADR 0123): the classes a new release's groups
        // and requests rules name are the node's, its application's
        // table's or its project's. One that none defines is a warning,
        // and a definition a level above replaces is a note.

        let made: Vec<(String, Box<ReleaseSpec>)> = plan
            .changes
            .iter()
            .filter_map(|change| match &change.action {
                Action::Deploy { app, id, spec, .. } if app == name => {
                    Some((id.clone(), spec.clone()))
                }
                _ => None,
            })
            .collect();

        for (id, spec) in made {
            let layered = crate::clients::of_app(
                name,
                &app.client_class,
                &spec.client_classes,
                &spec.source,
                &defined.client_classes,
            );
            let groups: Vec<(String, Vec<String>)> = spec
                .groups
                .iter()
                .map(|group| (group.name.clone(), group.client_class.clone()))
                .collect();

            for line in crate::clients::undefined(&groups, &spec.requests, &|class| {
                defined.client_classes.iter().any(|name| name == class)
                    || layered.names().any(|name| name == class)
            }) {
                plan.warnings.push(format!("{name}@{id}: {line}"));
            }

            for line in layered.replaced {
                if !plan.notes.contains(&line) {
                    plan.notes.push(line);
                }
            }
        }
    }

    plan_hosts(store, document, defined, &mut plan);
    plan_upstreams(store, document, &defined.places, &mut plan);
    plan_services(store, document, defined.services, &mut plan);
    plan_routes(store, document, defined, &mut plan);
    plan_overlays(store, document, defined, prune.any(), &mut plan);
    plan_conditions(store, document, file_conditions, &mut plan);
    plan.changes.extend(promotions);
    plan_budget(document, defined, &mut plan);

    if prune.any() {
        let before = plan.changes.len();
        plan_removals(store, document, &reach, &mut plan);

        // ADR 0123: `default` is shared by files that know nothing of
        // each other and by what commands made, so a prune reaches it
        // only when asked to by name. A release of an application the
        // files declare is the files' own to remove.

        let lost: Vec<String> = plan.changes[before..]
            .iter()
            .filter_map(|change| removed_object(&change.action))
            .filter(|(kind, key)| crate::deployments::owner_in(&owned, *kind, key).is_none())
            .map(|(kind, key)| format!("{} {key}", kind.as_str()))
            .collect();

        if prune == crate::deployments::Prune::Files && !lost.is_empty() {
            plan.errors.push(format!(
                "--prune would remove from the deployment default: {}; give the file a \
                 deployment key, or say --prune=default",
                lost.join(", ")
            ));
        }
    }

    // Section 4.14 (issues 1424 and 1425): what the classes the apply
    // adds to the node and takes away do to the releases that take
    // requests, whether or not the plan deploys them.

    let node = crate::clients::node_change(
        &crate::clients::taking_requests(store, &[]),
        &crate::clients::node_names(file_classes, store, &[]),
        &crate::clients::taking_requests(store, &plan.changes),
        &crate::clients::node_names(file_classes, store, &plan.changes),
    );

    for (lines, said) in [
        (&mut plan.notes, node.notes),
        (&mut plan.warnings, node.warnings),
    ] {
        for line in said {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }

    // Section 11.2 (ADR 0148): the names in the access log's lists and
    // in the filters that nothing defines once the apply is made. What
    // is so already is not said again.

    let filters = crate::filters::Filters::on_node(file_filters, store, &plan.changes);
    let filters_were = crate::filters::Filters::on_node(file_filters, store, &[]);
    plan.warnings.extend(filters.warnings(&filters_were, false));

    for line in filters.notes(&filters_were) {
        if !plan.notes.contains(&line) {
            plan.notes.push(line);
        }
    }

    let defines = plan.changes.iter().any(|change| {
        matches!(
            change.action,
            Action::PutRequestFilter { .. } | Action::RemoveRequestFilter { .. }
        )
    });

    if defines && let Some(circle) = filters.node_circle() {
        plan.errors.push(circle);
    }

    // Section 4.6 (issue 1428): what a release the apply adds asks for a
    // request that a cap lowers, the caps being those the apply leaves.

    let mut lowered = Vec::new();

    for change in &plan.changes {
        if let Action::Deploy { app, id, spec, .. } = &change.action {
            let around = crate::caps::Around::after(store, app, &plan.changes);

            for line in around.lowered(spec, &defined.limits) {
                lowered.push(format!("{app}@{id}: {line}"));
            }
        }
    }

    plan.warnings.extend(lowered);

    // ADR 0123: an object of `default` that another file declared last,
    // and that this apply changes, is replaced with a warning that names
    // that file.

    let last = store.declared_files().unwrap_or_default();

    for (object, file) in &declared.files {
        let (kind, key) = object;

        if let Some(other) = last.get(object)
            && other != file
            && !owned.contains_key(object)
            && plan
                .changes
                .iter()
                .any(|change| put_object(&change.action).is_some_and(|put| put == *object))
        {
            plan.warnings.push(format!(
                "{} {key} in the deployment default is replaced; the last apply that \
                 declared it was of {other}",
                kind.as_str()
            ));
        }
    }

    // ADR 0080: nothing that stays may name something this apply
    // removes, in the files or in another deployment.

    let dangling = crate::references::left_naming_removed(store, declared, &plan);
    plan.errors.extend(dangling);

    if let Some(refusal) = apply_no_host_refusal(store, &plan.changes, defined.local_names) {
        plan.errors.push(refusal);
    }

    plan
}

/// The object a planned removal takes away whole, by kind and name;
/// none for any other change, the removal of one release among them.
fn removed_object(action: &Action) -> Option<(crate::deployments::Kind, String)> {
    use crate::deployments::Kind;

    Some(match action {
        Action::RemoveApp { app } => (Kind::App, app.clone()),
        Action::RemoveHost { name } => (Kind::Host, name.clone()),
        Action::RemoveRoute { host, path } => {
            (Kind::Route, crate::deployments::route_key(host, path))
        }
        Action::RemoveUpstream { name } => (Kind::Upstream, name.clone()),
        Action::RemoveService { name } => (Kind::Service, name.clone()),
        Action::RemoveOverlay { name } => (Kind::Overlay, name.clone()),
        Action::RemoveCondition { name } => (Kind::Condition, name.clone()),
        Action::RemoveClientClass { name } => (Kind::ClientClass, name.clone()),
        Action::RemoveRequestFilter { name } => (Kind::RequestFilter, name.clone()),
        Action::RemoveRateLimit { name } => (Kind::RateLimit, name.clone()),
        _ => return None,
    })
}

/// The object a planned change writes, by kind and name: an application
/// for a change to its settings or releases. None for a removal.
fn put_object(action: &Action) -> Option<(crate::deployments::Kind, String)> {
    use crate::deployments::Kind;

    Some(match action {
        Action::SetAppIdentity { app, .. }
        | Action::SetAppPriority { app, .. }
        | Action::SetAppData { app, .. }
        | Action::SetAppPlaces { app, .. }
        | Action::SetAppVars { app, .. }
        | Action::SetAppAccessLog { app, .. }
        | Action::SetAppSettings { app, .. }
        | Action::Deploy { app, .. }
        | Action::Promote { app, .. } => (Kind::App, app.clone()),
        Action::PutHost { name, .. } => (Kind::Host, name.clone()),
        Action::PutRoute { route, .. } => (
            Kind::Route,
            crate::deployments::route_key(&route.host, &route.key()),
        ),
        Action::PutUpstream { name, .. } => (Kind::Upstream, name.clone()),
        Action::PutService { name, .. } => (Kind::Service, name.clone()),
        Action::PutOverlay { name, .. } => (Kind::Overlay, name.clone()),
        Action::PutCondition { name, .. } => (Kind::Condition, name.clone()),
        Action::PutClientClass { class, .. } => (Kind::ClientClass, class.name.clone()),
        Action::PutRequestFilter { filter, .. } => (Kind::RequestFilter, filter.name.clone()),
        Action::PutRateLimit { name, .. } => (Kind::RateLimit, name.clone()),
        _ => return None,
    })
}

/// How an apply runs: whether it prunes, and whether it holds every
/// release it adds.
#[derive(Debug, Clone, Copy)]
struct Applying<'a> {
    prune: bool,
    hold: bool,
    /// Which services the node runs.
    services: muru_config::ServicesAccepted,
    /// The daemon's machine-wide named places (issue 1030).
    places: &'a BTreeMap<String, muru_config::places::Named>,
    /// The names of its machine-wide named values (issue 1042).
    vars: &'a BTreeSet<String>,
    /// The releases a deploy is about to make (issue 1200).
    pending: &'a [Pending],
}

/// Issue 1054: the releases of `app` that run and take a change to its
/// places or vars when their processes next start, as a plan's change
/// says it; nothing when none runs.
fn taken_by(store: &Store, app: &str) -> String {
    let running: Vec<String> = store
        .releases(Some(app))
        .unwrap_or_default()
        .into_iter()
        .filter(|release| release.state.is_running())
        .map(|release| format!("{app}@{}", release.id))
        .collect();

    match running.as_slice() {
        [] => String::new(),
        [one] => format!("; {one} takes it when its processes next start"),
        [rest @ .., last] => format!(
            "; {} and {last} take it when their processes next start",
            rest.join(", ")
        ),
    }
}

/// The changes one application's table implies, and the promotion its
/// `serving` asks for, which the plan carries out after the routes.
/// `named` holds the releases the document's routes' traffic and its
/// overlays name.
fn plan_app(
    store: &Store,
    name: &str,
    app: &AppTable,
    applying: Applying<'_>,
    named: &BTreeSet<(String, String)>,
    plan: &mut Plan,
    provisioning: &crate::provision::Provisioning,
) -> Option<Change> {
    if !valid_name(name) {
        plan.errors.push(format!(
            "{name:?} is not a valid application name: lowercase letters, digits and hyphens, up to 63 characters"
        ));
        return None;
    }

    let stored = store.app(name).ok();

    if stored.is_none() {
        plan.changes.push(Change {
            action: Action::CreateApp {
                app: name.to_owned(),
            },
            detail: String::new(),
        });
    }

    // Section 10.9: the identity is set whenever the table says
    // something different from the record.

    if let Some(umask) = &app.umask
        && !crate::model::valid_umask(umask)
    {
        plan.errors.push(format!(
            "{name}: umask must be octal digits such as 027, not {umask:?}"
        ));
        return None;
    }

    if app.group.is_some() && app.user.is_none() {
        plan.errors
            .push(format!("{name}: a group needs a user as well"));
        return None;
    }

    let same = stored.as_ref().is_some_and(|stored| {
        stored.user == app.user && stored.group == app.group && stored.umask == app.umask
    });

    if !same && (stored.is_some() || app.user.is_some() || app.umask.is_some()) {
        plan.changes.push(Change {
            action: Action::SetAppIdentity {
                app: name.to_owned(),
                user: app.user.clone(),
                group: app.group.clone(),
                umask: app.umask.clone(),
            },
            detail: match &app.user {
                Some(user) => format!(
                    "user {user}{}{}",
                    app.group
                        .as_ref()
                        .map(|group| format!(", group {group}"))
                        .unwrap_or_default(),
                    app.umask
                        .as_ref()
                        .map(|umask| format!(", umask {umask}"))
                        .unwrap_or_default()
                ),
                None => "the daemon's own user".to_owned(),
            },
        });
    }

    let priority = app.priority.unwrap_or(0);

    if stored
        .as_ref()
        .map_or(priority != 0, |stored| stored.priority != priority)
    {
        plan.changes.push(Change {
            action: Action::SetAppPriority {
                app: name.to_owned(),
                priority,
            },
            detail: format!("priority {priority}"),
        });
    }

    // Issue 849: where the data directory and its parts are, which the
    // releases started after the apply use.

    if let Some(data_dir) = &app.data_dir
        && !Path::new(data_dir).is_absolute()
    {
        plan.errors.push(format!(
            "{name}: data_dir must be an absolute path, not {data_dir:?}"
        ));
        return None;
    }

    let data = muru_config::places::DataDirs::new(
        app.data_dir
            .as_deref()
            .map_or_else(|| PathBuf::from("/STATE/data").join(name), PathBuf::from),
        app.media_dir.as_deref(),
        app.uploads_dir.as_deref(),
    );

    if let Err(error) = data.check() {
        plan.errors.push(format!("{name}: {error}"));
        return None;
    }

    let same_data = stored.as_ref().map_or(
        app.data_dir.is_none() && app.media_dir.is_none() && app.uploads_dir.is_none(),
        |stored| {
            stored.data_dir == app.data_dir
                && stored.media_dir == app.media_dir
                && stored.uploads_dir == app.uploads_dir
        },
    );

    if !same_data {
        let mut parts = Vec::new();

        for (key, value) in [
            ("data_dir", &app.data_dir),
            ("media_dir", &app.media_dir),
            ("uploads_dir", &app.uploads_dir),
        ] {
            if let Some(value) = value {
                parts.push(format!("{key} {value}"));
            }
        }

        plan.changes.push(Change {
            action: Action::SetAppData {
                app: name.to_owned(),
                data_dir: app.data_dir.clone(),
                media_dir: app.media_dir.clone(),
                uploads_dir: app.uploads_dir.clone(),
            },
            detail: if parts.is_empty() {
                "the data directory in the state directory".to_owned()
            } else {
                parts.join(", ")
            },
        });
    }

    // Issue 1030: where the application's named places are, which the
    // releases started after the apply use. muructl apply has made a
    // relative path absolute, from the applied file's directory.

    let mut bound = muru_config::places::Bindings::new();

    if let Err(error) = muru_config::places::bind(
        &mut bound,
        &app.places,
        Path::new("/"),
        &format!("[app.{name}.places]"),
        muru_config::places::Paths::Any,
    ) {
        plan.errors.push(error);
        return None;
    }

    if let Some((place, binding)) = app.places.iter().find(|(_, binding)| {
        muru_config::places::reference(binding.path()).is_none()
            && !Path::new(binding.path()).is_absolute()
    }) {
        plan.errors.push(format!(
            "[app.{name}.places] place {place}: {:?} must be an absolute path or a place \
             reference",
            binding.path()
        ));
        return None;
    }

    if stored
        .as_ref()
        .map_or(!app.places.is_empty(), |stored| stored.places != app.places)
    {
        plan.changes.push(Change {
            action: Action::SetAppPlaces {
                app: name.to_owned(),
                places: app.places.clone(),
            },
            detail: if app.places.is_empty() {
                "no places bound".to_owned()
            } else {
                app.places
                    .iter()
                    .map(|(place, binding)| format!("{place} at {}", binding.path()))
                    .collect::<Vec<_>>()
                    .join(", ")
            } + &taken_by(store, name),
        });
    }

    // Issue 1042: the values of the application's named values, which
    // the processes started after the apply use.

    let mut set = muru_config::vars::Settings::new();

    if let Err(error) = muru_config::vars::set(&mut set, &app.vars, &format!("[app.{name}.vars]")) {
        plan.errors.push(error);
        return None;
    }

    if stored
        .as_ref()
        .map_or(!app.vars.is_empty(), |stored| stored.vars != app.vars)
    {
        plan.changes.push(Change {
            action: Action::SetAppVars {
                app: name.to_owned(),
                vars: app.vars.clone(),
            },
            detail: if app.vars.is_empty() {
                "no vars set".to_owned()
            } else {
                app.vars
                    .iter()
                    .map(|(var, value)| format!("{var} = {value:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            } + &taken_by(store, name),
        });
    }

    // Section 11.2: the application's own access log choice.

    let access_log = crate::model::AccessLogSpec::from_table(app);

    if let Err(error) = muru_config::check_access_log(
        access_log
            .access_log
            .as_ref()
            .map(muru_config::FilterNames::list),
        &access_log.access_log_exclude,
    ) {
        plan.errors.push(format!("{name}: {error}"));
    } else if stored.as_ref().map_or(!access_log.is_empty(), |stored| {
        stored.access_log != access_log
    }) {
        plan.changes.push(Change {
            detail: access_log.describe(),
            action: Action::SetAppAccessLog {
                app: name.to_owned(),
                access_log,
            },
        });
    }

    // Issue 899: the application's own release settings, which the
    // document states in full, as it states the rest of the table. The
    // keys alone are shown, since a variable's value may be private.

    let settings = match crate::app_settings::AppSettings::from_table(app) {
        Ok(settings) => settings,
        Err(error) => {
            plan.errors.push(format!("{name}: {error}"));
            return None;
        }
    };

    if stored
        .as_ref()
        .map_or(!settings.is_empty(), |stored| stored.settings != settings)
    {
        let keys: Vec<String> = settings.lines().into_iter().map(|(key, _)| key).collect();

        // ADR 0082: a file states the table in full, so a setting the
        // application has and the files do not is removed, and the plan
        // names it: muructl app set may have given it.

        let removed: Vec<String> = stored
            .as_ref()
            .map(|stored| stored.settings.lines())
            .unwrap_or_default()
            .into_iter()
            .map(|(key, _)| key)
            .filter(|key| !keys.contains(key))
            .collect();

        let removes = if removed.is_empty() {
            String::new()
        } else {
            format!("; removes {}", removed.join(", "))
        };

        plan.changes.push(Change {
            detail: if keys.is_empty() {
                format!("no settings of its own{removes}")
            } else {
                format!("{}{removes}", keys.join(", "))
            },
            action: Action::SetAppSettings {
                app: name.to_owned(),
                settings: Box::new(settings.clone()),
            },
        });
    }

    // Releases are resolved as a deploy would resolve them, from the
    // table, the document's settings for the application and the
    // source's own [tool.muru], never from an earlier release, so a file
    // means the same thing wherever it is applied.

    let mut deploys = Vec::new();

    for (id, table) in &app.release {
        if !valid_name(id) {
            plan.errors
                .push(format!("{name}@{id}: {id:?} is not a valid release id"));
            continue;
        }

        if let Some(refusal) = crate::detours::reserved_release(id) {
            plan.errors.push(format!("{name}@{id}: {refusal}"));
            continue;
        }

        if let Err(error) = muru_config::check_release_kind(table) {
            plan.errors.push(format!("{name}@{id}: {error}"));
            continue;
        }

        // Section 9.9: a managed HTTP release runs its command in cwd,
        // which stands in for the source directory.

        // Section 8.8: a source the daemon holds stands for the
        // directory, which the resolution finds in the store.

        let directory = table
            .cwd
            .as_deref()
            .or_else(|| table.source.as_ref().and_then(muru_config::Source::dir));
        let stored = table.source.as_ref().and_then(muru_config::Source::stored);

        let Some(source) = directory.or(stored.map(|_| "")) else {
            plan.errors
                .push(format!("{name}@{id} has no source directory"));
            continue;
        };

        let spec =
            match resolve_declared(name, table, &settings, source, provisioning).and_then(|spec| {
                refuse_project_services(applying.services, &spec.services).map(|()| spec)
            }) {
                Ok(spec) => spec,
                Err(error) => {
                    plan.errors.push(format!("{name}@{id}: {error}"));
                    continue;
                }
            };

        match store.release(name, id) {
            Ok(recorded) if recorded.spec == spec => plan.unchanged += 1,
            Ok(recorded) => plan.errors.push(format!(
                "{name}@{id} already exists with different settings ({}); releases are immutable, so declare a new release id",
                differences(&spec, &recorded.spec).join(", ")
            )),
            Err(_) => deploys.push((id.clone(), spec)),
        }
    }

    deploys.sort_by_key(|(id, _)| release_order(id));

    // Issue 1030: a bound place that no release of the application
    // declares or uses is a misspelling. Every release counts, those the
    // daemon has and those the files add, so that a binding an older
    // release still needs does not block a newer one that has dropped
    // the place; with no release at all there is nothing to compare.

    let kept: Vec<(String, ReleaseSpec)> = store
        .releases(Some(name))
        .unwrap_or_default()
        .into_iter()
        .map(|release| (release.id, release.spec))
        .collect();
    let pending: Vec<(String, ReleaseSpec)> = applying
        .pending
        .iter()
        .filter(|(app, _, _)| app == name)
        .map(|(_, id, spec)| (id.clone(), spec.clone()))
        .collect();
    let releases: Vec<&(String, ReleaseSpec)> =
        kept.iter().chain(&deploys).chain(&pending).collect();
    let specs: Vec<&ReleaseSpec> = releases.iter().map(|(_, spec)| spec).collect();

    // The same holds for a var the table sets (issue 1042), and the
    // checks are one for both kinds of name (`muru_config::named`).

    use muru_config::named::{Need, first_unused, needed};
    use muru_config::places::PlaceKind;
    use muru_config::vars::VarKind;

    if !specs.is_empty() {
        let places: Vec<_> = specs.iter().map(|spec| &spec.places).collect();
        let used = specs.iter().flat_map(|spec| crate::places::uses(spec));

        if let Some(refusal) =
            first_unused::<PlaceKind<'_>>(&bound, &places, used.map(|(_, place)| place))
        {
            plan.errors.push(format!("[app.{name}.places]: {refusal}"));
            return None;
        }

        let vars: Vec<_> = specs.iter().map(|spec| &spec.vars).collect();
        let used = specs.iter().flat_map(|spec| crate::places::var_uses(spec));

        if let Some(refusal) = first_unused::<VarKind<'_>>(&set, &vars, used.map(|(_, var)| var)) {
            plan.errors.push(format!("[app.{name}.vars]: {refusal}"));
            return None;
        }
    }

    // The table states the bindings in full, so one a file leaves out
    // goes. A place a release declares with no default must still be
    // bound, here or machine-wide, or the release could not start again,
    // and likewise a place the release's settings name and its source
    // does not declare, which only a binding defines. A var is held to
    // the same.

    for (id, spec) in &releases {
        let place_given =
            |place: &str| bound.contains_key(place) || applying.places.contains_key(place);

        let refusal =
            match needed::<PlaceKind<'_>>(&spec.places, &crate::places::uses(spec), &place_given) {
                Some(Need::Unset(place)) => Some(format!(
                    "place {place} has no directory: bind it with {}",
                    crate::places::how_to_bind(name, &place)
                )),
                Some(Need::Undeclared(setting, place)) => Some(format!(
                    "{setting}: place {place:?} is not declared; bind it with {}",
                    crate::places::how_to_bind(name, &place)
                )),
                None => None,
            };

        if let Some(refusal) = refusal {
            plan.errors.push(format!("{name}@{id}: {refusal}"));
            return None;
        }

        let var_given = |var: &str| set.contains_key(var) || applying.vars.contains(var);

        let refusal =
            match needed::<VarKind<'_>>(&spec.vars, &crate::places::var_uses(spec), &var_given) {
                Some(Need::Unset(var)) => Some(format!(
                    "var {var} has no value: set it with {}",
                    crate::places::how_to_set(name, &var)
                )),
                Some(Need::Undeclared(setting, var)) => Some(format!(
                    "{setting}: var {var:?} is not declared; set it with {}",
                    crate::places::how_to_set(name, &var)
                )),
                None => None,
            };

        if let Some(refusal) = refusal {
            plan.errors.push(format!("{name}@{id}: {refusal}"));
            return None;
        }
    }

    // Section 10.4: the release that serves, which `serving` names, else
    // the one release the apply adds, unless `--hold` holds them all. An
    // apply that adds several needs the key (ADR 0082): the order of ids
    // decides nothing, since an id such as a commit has none, and a
    // release removed while its file stayed was added again and given
    // the traffic in place of a newer one (issue 926). The other releases
    // the apply adds are held, and a release the daemon has that
    // `serving` names is promoted.

    let origin = stored
        .as_ref()
        .and_then(|stored| stored.serving_origin.clone());
    let current = stored.and_then(|stored| stored.current);
    let added: Vec<String> = deploys.iter().map(|(id, _)| id.clone()).collect();

    let (serving, moves) = match &app.serving {
        None if applying.hold => (current.clone(), false),
        None if added.len() > 1 => {
            plan.errors.push(format!(
                "{name}: the files add {} releases ({}) and do not say which serves; name one \
                 with the application's serving key, or hold them all with --hold",
                added.len(),
                added.join(", ")
            ));
            return None;
        }
        None => (
            added.last().cloned().or_else(|| current.clone()),
            !added.is_empty(),
        ),
        Some(serving) => {
            match check_serving(store, name, app, serving, current.as_deref(), applying.hold) {
                Ok((moves, warning)) => {
                    plan.warnings.extend(warning);
                    (Some(serving.clone()), moves)
                }
                Err(error) => {
                    plan.errors.push(format!("{name}: {error}"));
                    return None;
                }
            }
        }
    };

    // ADR 0082: an apply does not undo a rollback on its own. The files
    // still name the release a rollback took out of traffic, and applying
    // them, at a restart as much as by hand, would put it back.

    if moves
        && let Some(serving) = &serving
        && let Some(crate::model::ServingOrigin {
            how: crate::model::ServingSetBy::Rollback { from },
            at_unix_ms,
        }) = &origin
        && from == serving
    {
        plan.errors.push(format!(
            "{name}: serving names {serving}, which muructl rollback took out of traffic at {}; \
             name another release with serving, or promote it again with muructl rollout \
             bluegreen {name}@{serving}",
            crate::sinks::rfc3339(*at_unix_ms)
        ));
        return None;
    }

    // Any other move of traffic away from a release that applied files
    // did not make serving is allowed, and said: a command chose that
    // release, and this apply chooses another.

    if moves
        && let (Some(serving), Some(current)) = (&serving, &current)
        && serving != current
        && !matches!(
            origin,
            Some(crate::model::ServingOrigin {
                how: crate::model::ServingSetBy::Apply,
                ..
            })
        )
    {
        plan.warnings.push(format!(
            "{name}@{current} was made serving by a command, not by applied files; this apply \
             moves the application's traffic to {name}@{serving}"
        ));
    }

    // Section 10.4: `--prune` removes what the files do not declare, so
    // the release that serves must be one of theirs.

    if applying.prune
        && let Some(serving) = &serving
        && !app.release.contains_key(serving)
    {
        plan.errors.push(format!(
            "{name}@{serving} serves and the files do not declare it, so --prune would remove it; \
             declare it, or name a declared release with serving"
        ));
    }

    // A release that neither serves nor is named by a route's traffic or
    // an overlay is recorded and left stopped, for a rollout, a promotion
    // or a split to start; `--hold` starts every one held, as it does a
    // deploy.

    for (id, spec) in deploys {
        let added = if applying.hold {
            Added::Held
        } else if serving.as_ref() == Some(&id) {
            Added::Serving
        } else if named.contains(&(name.to_owned(), id.clone())) {
            Added::Held
        } else {
            Added::Stopped
        };

        plan.changes.push(Change {
            detail: format!("{}: {}", added.as_str(), describe(&spec)),
            action: Action::Deploy {
                app: name.to_owned(),
                id,
                spec: Box::new(spec),
                added,
            },
        });
    }

    // A release the daemon has is promoted once the routes are written.

    let serving = serving.filter(|serving| moves && !added.contains(serving))?;

    // Section 9.3: a release whose latest rollout rolled back failed its
    // gates or was aborted, and the files do not promote it past them.

    let rolled_back = store
        .rollouts(Some(name))
        .unwrap_or_default()
        .into_iter()
        .rfind(|rollout| rollout.candidate == serving)
        .filter(|rollout| rollout.state == crate::model::RolloutState::RolledBack);

    if let Some(rollout) = rolled_back {
        plan.errors.push(format!(
            "{name}: serving names {serving}, whose rollout rolled back ({}); name another \
             release, or promote it by hand with `muructl rollout bluegreen {name}@{serving}`",
            rollout.message
        ));
        return None;
    }

    Some(Change {
        detail: match &current {
            Some(current) => format!("serving in place of {name}@{current}"),
            None => "serving".to_owned(),
        },
        action: Action::Promote {
            app: name.to_owned(),
            id: serving,
        },
    })
}

/// Section 10.4: check the release an application's `serving` names
/// against the application's table and what the daemon has, and say
/// whether it moves the application's traffic, with a warning when the
/// files would undo a rollout under way once it ends. A rollout under
/// way moves the traffic itself, so `serving` may name its baseline or
/// its candidate and nothing else.
fn check_serving(
    store: &Store,
    name: &str,
    app: &AppTable,
    serving: &str,
    current: Option<&str>,
    hold: bool,
) -> Result<(bool, Option<String>), String> {
    if !app.release.contains_key(serving) && store.release(name, serving).is_err() {
        return Err(format!(
            "serving names {serving}, which is neither declared nor a release the daemon has"
        ));
    }

    if let Ok(Some(rollout)) = store.active_rollout(name) {
        let candidate = &rollout.candidate;

        if serving == candidate {
            return Ok((false, None));
        }

        if serving == rollout.baseline {
            return Ok((
                false,
                Some(format!(
                    "{name}: a rollout of {name}@{candidate} is under way, and once it promotes \
                     {candidate}, applying these files again promotes {serving} back; name \
                     {candidate} with serving to keep the rollout's outcome"
                )),
            ));
        }

        return Err(format!(
            "serving names {serving}, but a rollout of {name}@{candidate} is under way; let it \
             finish, or end it with `muructl rollout promote {name}` or `muructl rollout abort \
             {name}`, before naming another release"
        ));
    }

    let moves = current != Some(serving);

    if moves && hold {
        return Err(format!(
            "serving names {serving}, which would take the application's traffic, and --hold \
             leaves traffic where it is; give one or the other"
        ));
    }

    Ok((moves, None))
}

/// What the daemon's file sets that applied files are checked against:
/// the rate limits (section 4.15) and client classes (section 4.14) they
/// may name, the daemon's file's and, with `with_applied`, the applied
/// files' too, and the node's budget with what its releases hold
/// (section 7.4).
#[derive(Debug, Clone, Default)]
pub struct Defined {
    /// The `[rate_limit.NAME]` tables.
    pub rate_limits: Vec<String>,
    /// The classes of the `[[client_class]]` rules.
    pub client_classes: Vec<String>,
    /// The request filters of the daemon's file and its access log's
    /// lists (section 11.2).
    pub filters: crate::filters::File,
    /// The classes applications define for themselves (ADR 0123), each
    /// with the applications that do: no names of the node, which a
    /// route, a rate limit or an overlay therefore cannot use.
    pub scoped_classes: BTreeMap<String, BTreeSet<String>>,
    /// The `[condition.NAME]` tables (section 9.10).
    pub conditions: BTreeMap<String, muru_config::Condition>,
    /// The node's budget and what its releases hold.
    pub budget: crate::budget::View,
    /// The node's limits, whose caps bound what a release asks (section
    /// 4.6).
    pub limits: muru_edge::Limits,
    /// `[daemon] services`: which services the node runs (issue 1009).
    pub services: muru_config::ServicesAccepted,
    /// The machine-wide named places an upstream's roots may name (issue
    /// 1030), resolved.
    pub places: BTreeMap<String, muru_config::places::Named>,
    /// The names of the machine-wide named values (issue 1042).
    pub vars: BTreeSet<String>,
    /// Whether every listener answers the automatic names of a user
    /// daemon (section 4.3), so several applications may serve with no
    /// host declared.
    pub local_names: bool,
    /// The daemon's certificate store (section 4.3), whose entries a
    /// host's `tls` may name.
    pub certs: crate::certs::Store,
    /// Whether the daemon is the system's, which does not issue the
    /// development certificate.
    pub system: bool,
}

/// The refusal of a release that declares services on a node that
/// runs none of a project's.
pub fn refuse_project_services(
    accepted: muru_config::ServicesAccepted,
    services: &BTreeMap<String, muru_config::Service>,
) -> Result<(), String> {
    if services.is_empty() || accepted == muru_config::ServicesAccepted::All {
        return Ok(());
    }

    Err(format!(
        "it declares {} ({}), and this node runs no services of a project: services = \
         '{}' in the [daemon] table of the daemon's file",
        match services.len() {
            1 => "a service",
            _ => "services",
        },
        services.keys().cloned().collect::<Vec<_>>().join(", "),
        accepted.as_str()
    ))
}

impl Defined {
    /// Why `what` (`a route`) cannot name `class`, which the node does
    /// not define: applications define it for themselves, or nothing
    /// does.
    fn no_class(&self, class: &str, what: &str) -> String {
        match self.scoped_classes.get(class) {
            Some(apps) => crate::clients::scoped_refusal(class, apps, what),
            None => format!("no client class named {class}"),
        }
    }

    /// These names with the classes and limits of applied files: those
    /// `document` declares and, without `prune`, those recorded.
    fn with_applied(
        &self,
        store: &Store,
        document: &Document,
        stays: &dyn Fn(crate::deployments::Kind, &str) -> bool,
    ) -> Defined {
        use crate::deployments::Kind;

        let mut all = self.clone();
        all.client_classes
            .extend(document.client_class.iter().map(|class| class.name.clone()));
        all.scoped_classes = crate::clients::scoped_names(store);

        for (name, app) in &document.app {
            for class in &app.client_class {
                all.scoped_classes
                    .entry(class.name.clone())
                    .or_default()
                    .insert(name.clone());
            }
        }

        all.rate_limits.extend(document.rate_limit.keys().cloned());

        for (name, condition) in &document.condition {
            all.conditions
                .entry(name.clone())
                .or_insert_with(|| condition.clone());
        }

        // What is recorded and stays through this apply may be named
        // too: everything without a prune, and with one what it does not
        // reach, which is another deployment's (ADR 0080).

        for (name, condition) in store.conditions().unwrap_or_default() {
            if stays(Kind::Condition, &name) {
                all.conditions.entry(name).or_insert(condition);
            }
        }

        all.client_classes.extend(
            store
                .client_classes()
                .unwrap_or_default()
                .into_iter()
                .map(|(_, class)| class.name)
                .filter(|name| stays(Kind::ClientClass, name)),
        );
        all.rate_limits.extend(
            store
                .rate_limits()
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| stays(Kind::RateLimit, name)),
        );

        all
    }
}

/// Sections 4.14 and 4.15: the changes the document's client classes and
/// rate limits imply. A class's rule keeps its place among the applied
/// ones, a new one going after them, and with `prune` they take the
/// document's order; names the daemon's file defines are refused, as are
/// list files that are not absolute paths.
fn plan_clients(store: &Store, document: &Document, file: &Defined, prune: bool, plan: &mut Plan) {
    let stored = store.client_classes().unwrap_or_default();
    let mut next = stored
        .iter()
        .map(|(position, _)| position + 1)
        .max()
        .unwrap_or(0);
    let mut seen = BTreeSet::new();

    for (index, class) in document.client_class.iter().enumerate() {
        let name = &class.name;

        if !seen.insert(name.clone()) {
            plan.errors
                .push(format!("client_class {name} is declared twice"));
            continue;
        }

        if file.client_classes.contains(name) {
            plan.errors.push(format!(
                "client_class {name}: the daemon configuration file defines it"
            ));
            continue;
        }

        let relative = [&class.user_agent_list, &class.address_list, &class.ja4_list]
            .into_iter()
            .flatten()
            .find(|list| !Path::new(list).is_absolute());

        if let Some(list) = relative {
            plan.errors.push(format!(
                "client_class {name}: the list {list} must be an absolute path"
            ));
            continue;
        }

        // The edge's own parsing, with the lists read, checks the rule.

        let resolved = crate::clients::ClientPolicies::resolve(
            std::slice::from_ref(class),
            &BTreeMap::new(),
            Path::new("/"),
        );

        if let Err(error) = resolved {
            plan.errors.push(error);
            continue;
        }

        let recorded = stored.iter().find(|(_, stored)| &stored.name == name);

        let position = match recorded {
            _ if prune => index as i64,
            Some((position, _)) => *position,
            None => {
                next += 1;
                next - 1
            }
        };

        match recorded {
            Some((at, stored)) if stored == class && *at == position => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutClientClass {
                    class: Box::new(class.clone()),
                    position,
                    new: recorded.is_none(),
                },
                detail: describe_class(class),
            }),
        }
    }

    let stored_limits: BTreeMap<String, RateLimit> = store
        .rate_limits()
        .unwrap_or_default()
        .into_iter()
        .collect();

    for (name, limit) in &document.rate_limit {
        if file.rate_limits.contains(name) {
            plan.errors.push(format!(
                "rate_limit {name}: the daemon configuration file defines it"
            ));
            continue;
        }

        if let Err(error) = muru_config::check_rate_limit(name, limit) {
            plan.errors.push(error);
            continue;
        }

        match stored_limits.get(name) {
            Some(recorded) if recorded == limit => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutRateLimit {
                    name: name.clone(),
                    limit: Box::new(limit.clone()),
                    new: recorded.is_none(),
                },
                detail: format!(
                    "{}, {}",
                    limit.rate,
                    limit.action.as_deref().unwrap_or("reject")
                ),
            }),
        }
    }
}

/// Section 11.2: the changes the document's request filters imply. A name
/// the daemon's file defines is refused.
fn plan_filters(store: &Store, document: &Document, file: &Defined, plan: &mut Plan) {
    use muru_common::filters::Level;

    let stored = store.request_filters().unwrap_or_default();
    let mut seen = BTreeSet::new();
    let mut changes = Vec::new();

    for filter in &document.request_filter {
        let name = &filter.name;

        if !seen.insert(name.clone()) {
            plan.errors
                .push(format!("request_filter {name} is declared twice"));
            continue;
        }

        if file
            .filters
            .filters
            .iter()
            .any(|defined| defined.name == *name)
        {
            plan.errors.push(format!(
                "request_filter {name}: the daemon configuration file defines it"
            ));
            continue;
        }

        let read = match muru_config::read_request_filter(filter, Level::Operator) {
            Ok(read) => read,
            Err(error) => {
                plan.errors.push(error);
                continue;
            }
        };

        match stored.iter().find(|stored| stored.name == *name) {
            Some(stored) if stored == filter => plan.unchanged += 1,
            stored => changes.push(Change {
                action: Action::PutRequestFilter {
                    filter: Box::new(filter.clone()),
                    new: stored.is_none(),
                },
                detail: read.describe(),
            }),
        }
    }

    plan.changes.extend(changes);
}

/// What a class's rule matches on, as a phrase.
pub(crate) fn describe_class(class: &ClientClass) -> String {
    let inputs = [
        ("user_agent", !class.user_agent.is_empty()),
        ("user_agent_regex", !class.user_agent_regex.is_empty()),
        ("user_agent_list", class.user_agent_list.is_some()),
        ("addresses", !class.addresses.is_empty()),
        ("address_list", class.address_list.is_some()),
        ("ja4", !class.ja4.is_empty()),
        ("ja4_list", class.ja4_list.is_some()),
        ("headers", !class.headers.is_empty()),
        ("cookies", !class.cookies.is_empty()),
    ];
    let named: Vec<&str> = inputs
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(input, _)| input)
        .collect();
    let verified = class.verify.as_ref().map_or("", |_| ", verified");

    format!("matches {}{verified}", named.join(", "))
}

/// Section 4.14: the classes a `match` names that neither the daemon's
/// file nor an applied file defines; `default` is always defined.
fn unknown_classes(matches: Option<&muru_config::ClientMatch>, defined: &Defined) -> Vec<String> {
    unknown_among(
        matches.map_or(&[][..], |matches| &matches.client_class[..]),
        defined,
    )
}

/// The classes among `classes` that nothing defines.
fn unknown_among(classes: &[String], defined: &Defined) -> Vec<String> {
    classes
        .iter()
        .filter(|class| class.as_str() != "default" && !defined.client_classes.contains(class))
        .cloned()
        .collect()
}

/// Section 4.15: the rate limits `names` asks for that the daemon's file
/// does not define.
fn unknown_limits(names: &[String], defined: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| !defined.contains(name))
        .cloned()
        .collect()
}

/// Section 7.4: whether the releases the plan deploys, and the floors its
/// schedules and overlays raise, fit the node's budget as it stands;
/// warnings, since the node may hold less or more when they apply.
fn plan_budget(document: &Document, defined: &Defined, plan: &mut Plan) {
    let view = &defined.budget;

    if !view.budget.is_set() {
        return;
    }

    for change in &plan.changes {
        if let Action::Deploy {
            app,
            id,
            spec,
            added,
            ..
        } = &change.action
            && *added != Added::Stopped
            && let Err(why) = view.release_fits(app, spec, view.retained)
        {
            plan.warnings
                .push(format!("{app}@{id}: {why}, so its deploy would be refused"));
        }
    }

    let (schedules, _) = schedule_overlays(document);
    let overlays: Vec<(String, Overlay)> = document
        .overlay
        .clone()
        .into_iter()
        .chain(schedules)
        .collect();

    for entry in &overlays {
        for ((app, group), capacity) in crate::overlays::capacities(std::iter::once(entry)) {
            if capacity.floor == 0 {
                continue;
            }

            if let Err(why) = view.floor_fits(&app, &group, capacity.floor, None) {
                let what = if crate::overlays::is_schedule(&entry.0) {
                    "schedule"
                } else {
                    "overlay"
                };
                plan.warnings.push(format!(
                    "{what} {}: a floor of {} workers for {app} ({group} group) does not fit the node's budget as it stands: {why}",
                    entry.0, capacity.floor
                ));
            }
        }
    }
}

/// The changes the document's hosts imply (section 4.3): names are
/// checked, duplicates refused and certificates read, so a bad host
/// never reaches the edge.
fn plan_hosts(store: &Store, document: &Document, defined: &Defined, plan: &mut Plan) {
    let rate_limits = &defined.rate_limits[..];
    let stored: BTreeMap<String, VirtualHost> =
        store.hosts().unwrap_or_default().into_iter().collect();
    let mut seen_names: BTreeMap<String, String> = BTreeMap::new();
    let mut defaults = 0;

    for (name, host) in &document.host {
        if !valid_name(name) {
            plan.errors
                .push(format!("host {name:?} is not a valid name"));
            continue;
        }

        let mut valid = true;

        for missing in unknown_limits(&host.rate_limits, rate_limits) {
            plan.errors
                .push(format!("host {name}: no rate limit named {missing}"));
            valid = false;
        }

        for declared in &host.names {
            let normalized = muru_edge::routing::normalize(declared).into_owned();
            let label = normalized.strip_prefix("*.").unwrap_or(&normalized);

            if label.is_empty() || label.contains('*') || label.contains('/') {
                plan.errors
                    .push(format!("host {name}: {declared:?} is not a host name"));
                valid = false;
                continue;
            }

            if let Some(other) = seen_names.insert(normalized.clone(), name.clone())
                && other != *name
            {
                plan.errors.push(format!(
                    "host {name}: {normalized} is also a name of host {other}"
                ));
                valid = false;
            }
        }

        if host.names.is_empty() && !host.default {
            plan.errors
                .push(format!("host {name} has no names and is not the default"));
            valid = false;
        }

        if host.use_canonical_name && host.canonical.is_none() {
            plan.errors.push(format!(
                "host {name}: use_canonical_name needs a canonical name"
            ));
            valid = false;
        }

        if host.canonical_redirect.is_on() && host.canonical.is_none() {
            plan.errors.push(format!(
                "host {name}: canonical_redirect needs a canonical name"
            ));
            valid = false;
        }

        if let Some(canonical) = &host.canonical {
            let normalized = muru_edge::routing::normalize(canonical).into_owned();

            if normalized.is_empty() || normalized.contains('*') || normalized.contains('/') {
                plan.errors.push(format!(
                    "host {name}: canonical: {canonical:?} is not a host name"
                ));
                valid = false;
            }
        }

        // Sections 4.6 and 11.2: the host's caps on a request's limits
        // and its access log choice.

        if let Err(error) = muru_config::check_request_caps(host.limits.as_ref()) {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        if let Err(error) = muru_config::check_access_log(
            host.access_log.as_ref().map(muru_config::FilterNames::list),
            &host.access_log_exclude,
        ) {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        // Section 11.2: the format of the host's records and the file
        // that takes them. Hosts that share a file write it in one
        // format, so they name the same one or none.

        if let Err(error) = muru_config::check_access_log_format(host.access_log_format.as_deref())
        {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        if let Err(error) = muru_config::check_access_log_query(host.access_log_query.as_deref()) {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        if let Some(file) = &host.access_log_file {
            if let Err(error) = muru_config::check_access_log_file(file) {
                plan.errors.push(format!("host {name}: {error}"));
                valid = false;
            }

            let sharing = document
                .host
                .iter()
                .chain(
                    stored
                        .iter()
                        .filter(|(other, _)| !document.host.contains_key(*other)),
                )
                .find(|(other, table)| {
                    *other != name
                        && table.access_log_file.as_ref() == Some(file)
                        && table.access_log_format != host.access_log_format
                });

            if let Some((other, _)) = sharing {
                plan.errors.push(format!(
                    "host {name}: access_log_file {file} is also host {other}'s, with another access_log_format"
                ));
                valid = false;
            }
        }

        // Section 4.12: what the host's maintenance mode lets through.

        if let Some(table) = &host.maintenance
            && let Err(error) = muru_config::check_maintenance(table)
        {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        // Section 4.7: the host's rules for request and response
        // headers.

        if let Err(error) = muru_config::check_header_tables(
            host.request_headers.as_ref(),
            host.response_headers.as_ref(),
        ) {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        // Section 4.17: the host's own compression settings.

        if let Some(table) = &host.compression
            && let Err(error) = crate::daemon::compression_choice(table)
        {
            plan.errors
                .push(format!("host {name}: compression: {error}"));
            valid = false;
        }

        // Section 4.12: the host's error pages, with absolute file paths.

        if let Err(error) = check_error_tables(&host.error_pages, host.error_override.as_ref()) {
            plan.errors.push(format!("host {name}: {error}"));
            valid = false;
        }

        if host.default {
            defaults += 1;
        }

        // A store entry is checked as files are; the development
        // certificate is issued when the host is first served.

        if let Some(tls) = &host.tls {
            let loaded = defined
                .certs
                .files(tls, defined.system)
                .map_err(anyhow::Error::msg)
                .and_then(|(chain, key)| {
                    if tls.is_managed() {
                        return Ok(());
                    }

                    muru_edge::tls::load_pem_files(&chain, &key)
                        .and_then(|(chain, key)| muru_edge::tls::certified_key(chain, key))
                        .map(|_| ())
                });

            if let Err(error) = loaded {
                plan.errors.push(format!("host {name}: {error:#}"));
                valid = false;
            }
        }

        if !valid {
            continue;
        }

        match stored.get(name) {
            Some(recorded) if recorded == host => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutHost {
                    name: name.clone(),
                    host: Box::new(host.clone()),
                    new: recorded.is_none(),
                },
                detail: describe_host(host),
            }),
        }
    }

    if defaults > 1 {
        plan.errors
            .push("more than one host is the default".to_owned());
    }
}

/// The changes the document's routes imply (section 4.5).
fn plan_routes(store: &Store, document: &Document, defined: &Defined, plan: &mut Plan) {
    let stored: BTreeMap<(String, String), RouteTable> = store
        .routes()
        .unwrap_or_default()
        .into_iter()
        .map(|route| ((route.host.clone(), route.key()), route))
        .collect();
    let stored_hosts: Vec<String> = store
        .hosts()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let stored_apps: Vec<String> = store
        .apps()
        .unwrap_or_default()
        .into_iter()
        .map(|app| app.name)
        .collect();
    let stored_upstreams: Vec<String> = store
        .upstreams()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let known_upstream = |name: &str| {
        document.upstream.contains_key(name) || stored_upstreams.iter().any(|u| u == name)
    };
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut classes_at: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    let mut names: BTreeMap<&str, (&str, String)> = BTreeMap::new();

    // Section 9.10: a route's name is how overlays reach it, so it is
    // unique among the declared routes and those already recorded.

    for route in &stored_routes_named(&stored) {
        names.insert(route.0, (route.1, route.2.clone()));
    }

    for route in &document.route {
        let key = (route.host.clone(), route.key());
        let mut valid = true;

        if let Some(name) = &route.name {
            if !valid_name(name) {
                plan.errors.push(format!(
                    "route {} {}: {name:?} is not a valid name",
                    route.host, route.path
                ));
                valid = false;
            }

            match names.get(name.as_str()) {
                Some((host, path)) if (*host, path) != (route.host.as_str(), &key.1) => {
                    plan.errors.push(format!(
                        "route {} {}: the name {name} is the route {host} {path}'s",
                        route.host, route.path
                    ));
                    valid = false;
                }
                _ => {
                    names.insert(name, (&route.host, key.1.clone()));
                }
            }
        }

        if !route.path.starts_with('/') {
            plan.errors.push(format!(
                "route {} {}: the path must start with /",
                route.host, route.path
            ));
            valid = false;
        }

        if let Err(error) = muru_common::paths::check_text(&route.path) {
            plan.errors.push(format!(
                "route {} {}: the path {error}",
                route.host, route.path
            ));
            valid = false;
        }

        if !document.host.contains_key(&route.host) && !stored_hosts.contains(&route.host) {
            plan.errors.push(format!(
                "route {} {}: no host named {}",
                route.host, route.path, route.host
            ));
            valid = false;
        }

        // Section 4.9: a route names an application or a directory, and
        // a directory route's settings are checked here, before the edge
        // sees them.

        let fallback_app = route
            .fallback
            .as_ref()
            .and_then(|fallback| fallback.app.as_deref());
        let known_app =
            |app: &str| document.app.contains_key(app) || stored_apps.iter().any(|a| a == app);

        // Section 4.13: an upstream is a target like an application, and
        // a static route may fall back to one.

        let fallback_upstream = route
            .fallback
            .as_ref()
            .and_then(|fallback| fallback.upstream.as_deref());
        let targets = usize::from(!route.app.is_empty())
            + usize::from(!route.upstream.is_empty())
            + usize::from(route.static_dir.is_some());

        if targets > 1 {
            plan.errors.push(format!(
                "route {} {}: names more than one of an application, an upstream and a static directory",
                route.host, route.path
            ));
            valid = false;
        }

        if !route.upstream.is_empty() && !known_upstream(&route.upstream) {
            plan.errors.push(format!(
                "route {} {}: no upstream named {}",
                route.host, route.path, route.upstream
            ));
            valid = false;
        }

        if let Some(upstream) = fallback_upstream
            && !known_upstream(upstream)
        {
            plan.errors.push(format!(
                "route {} {}: no upstream named {upstream} for the fallback",
                route.host, route.path
            ));
            valid = false;
        }

        if fallback_app.is_some() && fallback_upstream.is_some() {
            plan.errors.push(format!(
                "route {} {}: the fallback names both an application and an upstream",
                route.host, route.path
            ));
            valid = false;
        }

        match (&route.static_dir, route.app.is_empty()) {
            (Some(_), false) => {}
            (None, true) if route.upstream.is_empty() => {
                plan.errors.push(format!(
                    "route {} {}: names neither an application, an upstream nor a static directory",
                    route.host, route.path
                ));
                valid = false;
            }
            (None, true) => {
                if route.fallback.is_some() || route.cache.is_some() || !route.index.is_empty() {
                    plan.warnings.push(format!(
                        "route {} {}: index, fallback and cache apply to static routes only",
                        route.host, route.path
                    ));
                }

                if route.traffic.is_some() {
                    plan.errors.push(format!(
                        "route {} {}: traffic needs an application; an upstream route has no releases to share",
                        route.host, route.path
                    ));
                    valid = false;
                }
            }
            (Some(directory), true) => {
                if !Path::new(directory).is_dir() {
                    plan.errors.push(format!(
                        "route {} {}: {directory} is not a directory",
                        route.host, route.path
                    ));
                    valid = false;
                }

                if let Some(app) = fallback_app
                    && !known_app(app)
                {
                    plan.errors.push(format!(
                        "route {} {}: no application named {app} for the fallback",
                        route.host, route.path
                    ));
                    valid = false;
                }

                if let Some(text) = route
                    .cache
                    .as_ref()
                    .and_then(|cache| cache.max_age.as_deref())
                    && let Err(error) = muru_config::parse_duration(text)
                {
                    plan.errors.push(format!(
                        "route {} {}: cache.max_age: {error}",
                        route.host, route.path
                    ));
                    valid = false;
                }

                if let Some(case) = route.case.as_deref()
                    && !["strict", "insensitive"].contains(&case)
                {
                    plan.errors.push(format!(
                        "route {} {}: case must be strict or insensitive, not {case:?}",
                        route.host, route.path
                    ));
                    valid = false;
                }
            }
            (None, false) => {
                if !known_app(&route.app) {
                    plan.errors.push(format!(
                        "route {} {}: no application named {}",
                        route.host, route.path, route.app
                    ));
                    valid = false;
                }

                if route.fallback.is_some() || route.cache.is_some() || !route.index.is_empty() {
                    plan.warnings.push(format!(
                        "route {} {}: index, fallback and cache apply to static routes only",
                        route.host, route.path
                    ));
                }
            }
        }

        // Section 4.5: what the route strips is a leading part of its
        // own path, and a static route strips only for its fallback.

        if let Err(error) = muru_config::check_strip_prefix(route) {
            plan.errors
                .push(format!("route {} {}: {error}", route.host, route.path));
            valid = false;
        }

        let static_fallback = fallback_app.is_some() || fallback_upstream.is_some();

        if route.strip_prefix.is_some() && route.static_dir.is_some() && !static_fallback {
            plan.errors.push(format!(
                "route {} {}: strip_prefix applies to a static route's fallback application or \
                 upstream, and this route has none; the directory is served relative to the \
                 route's path already",
                route.host, route.path
            ));
            valid = false;
        }

        // Section 4.15: the route's rate limits, method restrictions and
        // mode.

        if let Err(error) = muru_config::check_route_policies(route) {
            plan.errors
                .push(format!("route {} {}: {error}", route.host, route.path));
            valid = false;
        }

        for missing in unknown_limits(&route.rate_limits, &defined.rate_limits) {
            plan.errors.push(format!(
                "route {} {}: no rate limit named {missing}",
                route.host, route.path
            ));
            valid = false;
        }

        // Section 4.14: the classes a route and its policy are for are
        // the daemon's, and two routes with one path are for different
        // classes.

        let pinned = route
            .traffic
            .iter()
            .flat_map(|traffic| traffic.classes.keys().cloned())
            .collect::<Vec<_>>();
        let named = muru_config::ClientMatch {
            client_class: pinned,
        };

        for class in unknown_classes(route.matches.as_ref(), defined)
            .into_iter()
            .chain(unknown_classes(Some(&named), defined))
        {
            plan.errors.push(format!(
                "route {} {}: {}",
                route.host,
                route.path,
                defined.no_class(&class, "a route")
            ));
            valid = false;
        }

        let at = classes_at
            .entry((route.host.as_str(), route.path.as_str()))
            .or_default();

        if let Some(class) = route
            .classes()
            .iter()
            .find(|class| at.contains(&class.as_str()))
        {
            plan.errors.push(format!(
                "route {} {}: another route with the path is for client class {class}",
                route.host, route.path
            ));
            valid = false;
        }

        at.extend(route.classes().iter().map(String::as_str));

        // Sections 4.6 and 4.11: the body limit, and the upload keys, which
        // need an application to hand the files to.

        match muru_config::check_upload(route) {
            Ok(Some(_)) if route.app.is_empty() => {
                plan.errors.push(format!(
                    "route {} {}: upload needs an application; static and upstream routes take none",
                    route.host, route.path
                ));
                valid = false;
            }
            Ok(_) => {}
            Err(error) => {
                plan.errors
                    .push(format!("route {} {}: {error}", route.host, route.path));
                valid = false;
            }
        }

        // Section 4.6: what becomes of a body without a length, or with
        // a content coding, is the application's to be given, so only a
        // route to one says.

        let bodies =
            muru_config::check_chunked_body(route.chunked_body.as_deref(), route.upload.is_some())
                .and_then(|()| {
                    muru_config::check_request_encoding(route.request_encoding.as_deref())
                })
                .and_then(|()| {
                    let stray = [
                        ("chunked_body", route.chunked_body.is_some()),
                        ("request_encoding", route.request_encoding.is_some()),
                    ];

                    match stray.iter().find(|(_, set)| *set && route.app.is_empty()) {
                        Some((key, _)) => Err(format!(
                            "{key} needs an application; static and upstream routes take none"
                        )),
                        None => Ok(()),
                    }
                });

        if let Err(error) = bodies {
            plan.errors
                .push(format!("route {} {}: {error}", route.host, route.path));
            valid = false;
        }

        // Section 4.23: the route's rewrite rules.

        if let Some(rewrite) = &route.rewrite
            && let Err(error) = muru_config::check_rewrite_rules(rewrite.rules())
        {
            plan.errors
                .push(format!("route {} {}: {error}", route.host, route.path));
            valid = false;
        }

        // Section 4.17: the route's own compression settings.

        if let Some(table) = &route.compression
            && let Err(error) = crate::daemon::compression_choice(table)
        {
            plan.errors.push(format!(
                "route {} {}: compression: {error}",
                route.host, route.path
            ));
            valid = false;
        }

        // Section 9.4: a traffic policy names releases of the route's
        // application that exist or are declared, with shares that fit.

        if let Some(traffic) = &route.traffic {
            let app = if route.app.is_empty() {
                fallback_app
            } else {
                Some(route.app.as_str())
            };

            match app {
                None => {
                    plan.errors.push(format!(
                        "route {} {}: traffic needs an application; a static route takes it through its fallback",
                        route.host, route.path
                    ));
                    valid = false;
                }
                Some(app) => {
                    for id in traffic.split.keys().chain(traffic.classes.values()) {
                        // Section 4.13: a share may go to an upstream.

                        if let Some(upstream) = id.strip_prefix(muru_edge::routing::UPSTREAM_PREFIX)
                        {
                            if !known_upstream(upstream) {
                                plan.errors.push(format!(
                                    "route {} {}: traffic names upstream {upstream}, which does not exist",
                                    route.host, route.path
                                ));
                                valid = false;
                            }

                            continue;
                        }

                        let declared = document
                            .app
                            .get(app)
                            .is_some_and(|table| table.release.contains_key(id));

                        if !declared && store.release(app, id).is_err() {
                            plan.errors.push(format!(
                                "route {} {}: traffic names {app}@{id}, which does not exist",
                                route.host, route.path
                            ));
                            valid = false;
                        }
                    }
                }
            }

            if traffic.split.values().sum::<u32>() > 100 {
                plan.errors.push(format!(
                    "route {} {}: traffic.split adds up to more than 100 percent",
                    route.host, route.path
                ));
                valid = false;
            }

            if let Some(key) = traffic.hash_key.as_deref()
                && !matches!(key, "cookie" | "client")
                && !matches!(key.split_once(':'), Some(("header" | "cookie", name)) if !name.is_empty())
            {
                plan.errors.push(format!(
                    "route {} {}: traffic.hash_key must be cookie, header:NAME, cookie:NAME or client, not {key:?}",
                    route.host, route.path
                ));
                valid = false;
            }

            if let Some(text) = traffic.sticky_grace.as_deref()
                && let Err(error) = muru_config::parse_duration(text)
            {
                plan.errors.push(format!(
                    "route {} {}: traffic.sticky_grace: {error}",
                    route.host, route.path
                ));
                valid = false;
            }
        }

        // Section 4.12: the route's error pages.

        if let Err(error) = check_error_tables(&route.error_pages, route.error_override.as_ref()) {
            plan.errors
                .push(format!("route {} {}: {error}", route.host, route.path));
            valid = false;
        }

        // Section 4.16: the check's handler must be an application, and
        // the table well formed.

        if let Some(auth) = &route.auth {
            if let Err(error) = muru_config::check_auth(auth) {
                plan.errors
                    .push(format!("route {} {}: {error}", route.host, route.path));
                valid = false;
            } else if !auth.app.is_empty() && !known_app(&auth.app) {
                plan.errors.push(format!(
                    "route {} {}: auth.app names {}, which is not an application",
                    route.host, route.path, auth.app
                ));
                valid = false;
            } else if !auth.upstream.is_empty() && !known_upstream(&auth.upstream) {
                plan.errors.push(format!(
                    "route {} {}: auth.upstream names {}, which is not an upstream",
                    route.host, route.path, auth.upstream
                ));
                valid = false;
            }
        }

        // Section 4.10: the applications, or trusted upstreams (section
        // 4.13), a route accepts redirects from must exist.

        for app in &route.accept_redirects_from {
            if !known_app(app) && !known_upstream(app) {
                plan.errors.push(format!(
                    "route {} {}: accept_redirects_from names {app}, which is neither an application nor an upstream",
                    route.host, route.path
                ));
                valid = false;
            }
        }

        if seen.contains(&key) {
            plan.errors
                .push(format!("route {} {} is declared twice", route.host, key.1));
            valid = false;
        }

        seen.push(key.clone());

        if !valid {
            continue;
        }

        match stored.get(&key) {
            Some(recorded) if recorded == route => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutRoute {
                    route: Box::new(route.clone()),
                    new: recorded.is_none(),
                },
                detail: {
                    let mut detail = match (&route.static_dir, &route.traffic) {
                        (Some(directory), _) => describe_static_route(directory, route),
                        (None, Some(traffic)) => {
                            format!(
                                "to {}, {}",
                                route_target(route),
                                describe_traffic(Some(traffic))
                            )
                        }
                        (None, None) => format!("to {}", route_target(route)),
                    };

                    if let Some(prefix) = &route.strip_prefix {
                        detail.push_str(&format!(", strip_prefix {prefix}"));
                    }

                    if route.internal == Some(true) {
                        detail.push_str(", internal");
                    }

                    if !route.accept_redirects_from.is_empty() {
                        detail.push_str(&format!(
                            ", redirects from {}",
                            route.accept_redirects_from.join(", ")
                        ));
                    }

                    if let Some(auth) = &route.auth {
                        detail.push_str(&format!(", auth by {} {}", auth_handler(auth), auth.path));
                    }

                    detail
                },
            }),
        }
    }
}

/// The handler of a check as plans and listings name it: the
/// application, or `upstream NAME`.
pub fn auth_handler(auth: &muru_config::Auth) -> String {
    if auth.upstream.is_empty() {
        auth.app.clone()
    } else {
        format!("upstream {}", auth.upstream)
    }
}

/// The changes the document's HTTP upstreams imply (section 4.13).
/// The recorded routes with names, as (name, host, key).
fn stored_routes_named(
    stored: &BTreeMap<(String, String), RouteTable>,
) -> Vec<(&str, &str, String)> {
    stored
        .values()
        .filter_map(|route| {
            route
                .name
                .as_deref()
                .map(|name| (name, route.host.as_str(), route.key()))
        })
        .collect()
}

/// Section 9.10 (issue 123): the named conditions a document declares,
/// each checked, with a warning for one with no hysteresis.
fn plan_conditions(
    store: &Store,
    document: &Document,
    file: &BTreeMap<String, muru_config::Condition>,
    plan: &mut Plan,
) {
    let stored: BTreeMap<String, muru_config::Condition> =
        store.conditions().unwrap_or_default().into_iter().collect();

    for (name, condition) in &document.condition {
        // ADR 0079: a name the daemon's file defines is the node's, as
        // for a client class and a rate limit, where an applied
        // condition of that name was left out with a line in the log.

        if file.contains_key(name) {
            plan.errors.push(format!(
                "condition {name}: the daemon configuration file defines it"
            ));
            continue;
        }

        match muru_config::condition::check(name, condition) {
            Ok(warnings) => plan.warnings.extend(warnings),
            Err(error) => {
                plan.errors.push(error);
                continue;
            }
        }

        match stored.get(name) {
            Some(recorded) if recorded == condition => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutCondition {
                    name: name.clone(),
                    condition: Box::new(condition.clone()),
                    new: recorded.is_none(),
                },
                detail: condition.when.clone(),
            }),
        }
    }
}

/// Section 9.10 (issue 689): a warning when an overlay sends the traffic of
/// an application its condition's request signals read elsewhere, a
/// static snapshot or another target in its place, so the figure goes
/// unknown and the condition can never resolve the overlay by it. A route
/// for a client class does the same to a term that picks that class out
/// of the application's requests (issue 725). A latched overlay is ended
/// by hand, not by its condition, so it is not warned about (issue 729).
fn starved(
    name: &str,
    overlay: &Overlay,
    condition: &str,
    table: &muru_config::Condition,
    route_apps: &BTreeMap<String, String>,
) -> Vec<String> {
    use muru_config::condition::Kind;

    if overlay.latch == Some(true) {
        return Vec::new();
    }

    // The applications the request terms read, each with the client
    // class the term picks out, when it does.

    let read: BTreeSet<(String, Option<String>)> = std::iter::once(table.when.as_str())
        .chain(table.clear_when.as_deref())
        .filter_map(|text| muru_config::condition::parse(text).ok())
        .flat_map(|expr| {
            expr.terms()
                .into_iter()
                .filter(|term| term.signal.kind != Kind::Gauge)
                .filter_map(|term| {
                    let app = term.label("app")?.to_owned();
                    Some((app, term.label("client_class").map(str::to_owned)))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let reads_app = |app: &str| read.iter().any(|(read_app, _)| read_app == app);
    let reads_class = |app: &str, class: &str| {
        read.iter()
            .any(|(read_app, read_class)| read_app == app && read_class.as_deref() == Some(class))
    };
    let mut found = BTreeSet::new();

    for (route, change) in &overlay.routes {
        let Some(app) = route_apps.get(route) else {
            continue;
        };

        if change.target.is_some() && reads_app(app) {
            found.insert(format!(
                "overlay {name} takes {app}'s traffic away from what condition {condition} reads, so the condition cannot see the application recover and may never resolve; resolve it on another signal, such as upstream_healthy, or set latch = true and end it by hand"
            ));
        }

        for (class, class_change) in change.client_routes.iter().flatten() {
            if class_change.target.is_some() && reads_class(app, class) {
                found.insert(format!(
                    "overlay {name} takes {app}'s {class} requests away from what condition {condition} reads, so the condition sees none of them and may resolve while they keep coming; rate-limit the class instead, or read the class's share of every request, without app"
                ));
            }
        }
    }

    found.into_iter().collect()
}

/// Section 9.10: the overlays a document declares, checked against the
/// routes, applications, upstreams and rate limits they name, and
/// against each other.
fn plan_overlays(
    store: &Store,
    document: &Document,
    defined: &Defined,
    prune: bool,
    plan: &mut Plan,
) {
    let stored: BTreeMap<String, Overlay> =
        store.overlays().unwrap_or_default().into_iter().collect();
    let states: BTreeMap<String, crate::model::OverlayState> = store
        .overlay_states()
        .unwrap_or_default()
        .into_iter()
        .map(|state| (state.name.clone(), state))
        .collect();
    let stored_routes = store.routes().unwrap_or_default();
    let mut route_names: BTreeMap<String, String> = document
        .route
        .iter()
        .filter_map(|route| route.name.clone().map(|name| (name, route.app.clone())))
        .collect();

    if !prune {
        for route in &stored_routes {
            if let Some(name) = &route.name {
                route_names
                    .entry(name.clone())
                    .or_insert_with(|| route.app.clone());
            }
        }
    }

    let stored_apps: Vec<String> = store
        .apps()
        .unwrap_or_default()
        .into_iter()
        .map(|app| app.name)
        .collect();
    let known_app =
        |app: &str| document.app.contains_key(app) || stored_apps.iter().any(|name| name == app);
    let stored_upstreams: Vec<String> = store
        .upstreams()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let known_upstream = |name: &str| {
        document.upstream.contains_key(name) || stored_upstreams.iter().any(|u| u == name)
    };

    // Section 7.5: each application's schedules are overlays named
    // APP.NAME, checked and recorded as the declared ones are.

    let (schedules, schedule_errors) = schedule_overlays(document);
    plan.errors.extend(schedule_errors);

    for (name, overlay) in document.overlay.iter().chain(schedules.iter()) {
        if !valid_name(name) && !schedules.contains_key(name) {
            plan.errors
                .push(format!("overlay {name:?} is not a valid name"));
            continue;
        }

        let mut errors = Vec::new();

        if let Err(error) = muru_config::check_overlay(name, overlay) {
            errors.push(error);
        }

        // Section 9.10 (issue 689): the condition it names, and whether
        // it takes away the traffic its condition reads.

        if let Some(condition) = overlay
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.condition.as_deref())
        {
            match defined.conditions.get(condition) {
                None => errors.push(format!("overlay {name}: no condition is named {condition}")),
                Some(table) => {
                    plan.warnings
                        .extend(starved(name, overlay, condition, table, &route_names))
                }
            }
        }

        for (route, change) in &overlay.routes {
            if !route_names.contains_key(route) {
                errors.push(format!("overlay {name}: no route is named {route}"));
            }

            // The route's own changes, then each route for a class.

            let changes = std::iter::once((format!("routes.{route}"), change)).chain(
                change
                    .client_routes
                    .iter()
                    .flatten()
                    .map(|(class, class_change)| {
                        (
                            format!("routes.{route}.client_routes.{class}"),
                            class_change,
                        )
                    }),
            );

            for (field, change) in changes {
                for limit in change.rate_limits.iter().flatten() {
                    if !defined.rate_limits.contains(limit) {
                        errors.push(format!(
                            "overlay {name}: {field}: no rate limit named {limit}"
                        ));
                    }
                }

                // Issue 779: a page file is checked here, as a route's and
                // a host's are, rather than by the edge at activation.

                for (key, page) in change.error_pages.iter().flatten() {
                    if let Some(file) = &page.file
                        && !Path::new(file).is_file()
                    {
                        errors.push(format!(
                            "overlay {name}: {field}.error_pages.{key}: {file} is not a file"
                        ));
                    }
                }

                let Some(target) = &change.target else {
                    continue;
                };

                if let Some(app) = &target.app
                    && !known_app(app)
                {
                    errors.push(format!(
                        "overlay {name}: {field}: no application named {app}"
                    ));
                }

                if let Some(upstream) = &target.upstream
                    && !known_upstream(upstream)
                {
                    errors.push(format!(
                        "overlay {name}: {field}: no upstream named {upstream}"
                    ));
                }

                if let Some(directory) = &target.static_dir
                    && !Path::new(directory).is_dir()
                {
                    errors.push(format!(
                        "overlay {name}: {field}: {directory} is not a directory"
                    ));
                }
            }

            for class in change.client_routes.iter().flat_map(BTreeMap::keys) {
                if class != "default" && !defined.client_classes.contains(class) {
                    errors.push(format!(
                        "overlay {name}: routes.{route}.client_routes: {}",
                        defined.no_class(class, "an overlay")
                    ));
                }
            }
        }

        for app in overlay.apps.keys() {
            if !known_app(app) {
                errors.push(format!("overlay {name}: no application named {app}"));
            }
        }

        if let Some(ready) = overlay
            .preconditions
            .as_ref()
            .and_then(|preconditions| preconditions.release_ready.as_deref())
            && precondition_release(ready, overlay, &route_names).is_none()
        {
            errors.push(format!(
                "overlay {name}: release_ready {ready:?} must be app@release, or a release when the overlay changes routes of one application"
            ));
        }

        if let Some(release) = overlay
            .warm_up
            .as_ref()
            .and_then(|warm_up| warm_up.start_release.as_deref())
            && precondition_release(release, overlay, &route_names).is_none()
        {
            errors.push(format!(
                "overlay {name}: warm_up.start_release {release:?} must be app@release, or a release when the overlay changes routes of one application"
            ));
        }

        if !errors.is_empty() {
            plan.errors.extend(errors);
            continue;
        }

        match stored.get(name) {
            Some(recorded) if recorded == overlay => plan.unchanged += 1,
            recorded => {
                let cleared = recorded.and_then(|recorded| {
                    crate::overlays::cleared_by_change(recorded, overlay, states.get(name))
                });
                plan.changes.push(Change {
                    action: Action::PutOverlay {
                        name: name.clone(),
                        overlay: Box::new(overlay.clone()),
                        new: recorded.is_none(),
                        cleared,
                    },
                    detail: describe_overlay(overlay),
                });
            }
        }
    }

    // Overlays that would set the same field need priorities, among the
    // declared ones and those already recorded that stay.

    let mut all = document.overlay.clone();
    all.extend(schedules);

    if !prune {
        for (name, overlay) in stored {
            all.entry(name).or_insert(overlay);
        }
    }

    plan.errors.extend(crate::overlays::conflicts(&all));

    // Issue 712: a floor above a cap on the same group, which the cap wins
    // while both are active.

    plan.warnings
        .extend(crate::overlays::floor_cap_conflicts(&all));
}

/// Section 7.5: the overlays the applications' `[[app.NAME.schedule]]`
/// entries stand for, by name, and what is wrong with the entries.
fn schedule_overlays(document: &Document) -> (BTreeMap<String, Overlay>, Vec<String>) {
    let mut overlays = BTreeMap::new();
    let mut errors = Vec::new();

    for (app, table) in &document.app {
        for schedule in &table.schedule {
            if !valid_name(&schedule.name) {
                errors.push(format!(
                    "app {app}: schedule {:?} is not a valid name",
                    schedule.name
                ));
                continue;
            }

            let name = format!("{app}.{}", schedule.name);

            if overlays.insert(name, schedule.overlay(app)).is_some() {
                errors.push(format!(
                    "app {app}: two schedules are named {}",
                    schedule.name
                ));
            }
        }
    }

    (overlays, errors)
}

/// The release an overlay's `release_ready` names, as (app, release):
/// app@release, or a release of the one application its routes belong to.
pub fn precondition_release(
    ready: &str,
    overlay: &Overlay,
    route_apps: &BTreeMap<String, String>,
) -> Option<(String, String)> {
    if let Some((app, release)) = ready.split_once('@') {
        return (!app.is_empty() && !release.is_empty())
            .then(|| (app.to_owned(), release.to_owned()));
    }

    let apps: BTreeSet<&String> = overlay
        .routes
        .keys()
        .filter_map(|route| route_apps.get(route))
        .filter(|app| !app.is_empty())
        .collect();

    match apps.into_iter().collect::<Vec<_>>().as_slice() {
        [app] => Some(((*app).clone(), ready.to_owned())),
        _ => None,
    }
}

/// An overlay for the report: what triggers it and what it changes.
fn describe_overlay(overlay: &Overlay) -> String {
    let mut parts = Vec::new();

    parts.push(crate::overlays::describe_trigger(overlay));

    if !overlay.routes.is_empty() {
        parts.push(format!(
            "routes {}",
            overlay
                .routes
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    if !overlay.apps.is_empty() {
        parts.push(format!(
            "apps {}",
            overlay.apps.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    parts.join("; ")
}

/// Section 9.17: the services a document declares, each checked as its
/// table is and compared with what is recorded, with what the change
/// does to its instances as the detail.
fn plan_services(
    store: &Store,
    document: &Document,
    accepted: muru_config::ServicesAccepted,
    plan: &mut Plan,
) {
    // Issue 1009: a node set to run no services refuses the tables,
    // those already recorded with them, so the file says what runs.

    if accepted == muru_config::ServicesAccepted::None && !document.service.is_empty() {
        plan.errors.push(format!(
            "[service.{}]: this node runs no services: services = 'none' in the [daemon] \
             table of the daemon's file",
            document.service.keys().next().expect("not empty")
        ));
        return;
    }

    let stored: BTreeMap<String, muru_config::Service> = store
        .services()
        .unwrap_or_default()
        .into_iter()
        .map(|stored| (stored.name, stored.service))
        .collect();

    for (name, service) in &document.service {
        if !valid_name(name) {
            plan.errors
                .push(format!("service {name:?} is not a valid name"));
            continue;
        }

        if let Err(error) = muru_config::check_node_service(service) {
            plan.errors.push(format!("service {name}: {error}"));
            continue;
        }

        if let Some(cwd) = &service.cwd
            && !Path::new(cwd).is_dir()
        {
            plan.errors
                .push(format!("service {name}: cwd: {cwd} is not a directory"));
            continue;
        }

        match stored.get(name) {
            Some(recorded) if recorded == service => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutService {
                    name: name.clone(),
                    service: Box::new(service.clone()),
                    new: recorded.is_none(),
                },
                detail: crate::services::describe_change(recorded, service),
            }),
        }
    }
}

fn plan_upstreams(
    store: &Store,
    document: &Document,
    places: &BTreeMap<String, muru_config::places::Named>,
    plan: &mut Plan,
) {
    let stored: BTreeMap<String, UpstreamTable> =
        store.upstreams().unwrap_or_default().into_iter().collect();

    for (name, upstream) in &document.upstream {
        if !valid_name(name) {
            plan.errors
                .push(format!("upstream {name:?} is not a valid name"));
            continue;
        }

        let mut valid = true;

        if let Err(error) = muru_config::check_upstream(upstream) {
            plan.errors.push(format!("upstream {name}: {error}"));
            valid = false;
        }

        // Issue 1030: a root that names a place names one of the
        // daemon's machine-wide ones.

        for root in &upstream.sendfile_roots {
            if valid && let Err(error) = muru_config::upstream_root(root, places) {
                plan.errors
                    .push(format!("upstream {name}: sendfile_roots: {error}"));
                valid = false;
            }
        }

        if let Some(ca) = upstream.tls.as_ref().and_then(|tls| tls.ca.as_deref())
            && let Err(error) = std::fs::read_to_string(ca)
        {
            plan.errors
                .push(format!("upstream {name}: tls.ca: reading {ca}: {error}"));
            valid = false;
        }

        if !valid {
            continue;
        }

        match stored.get(name) {
            Some(recorded) if recorded == upstream => plan.unchanged += 1,
            recorded => plan.changes.push(Change {
                action: Action::PutUpstream {
                    name: name.clone(),
                    upstream: Box::new(upstream.clone()),
                    new: recorded.is_none(),
                },
                detail: describe_upstream(upstream),
            }),
        }
    }
}

/// An upstream for the report: its addresses, protocol and checks.
fn describe_upstream(upstream: &UpstreamTable) -> String {
    let mut parts = vec![
        upstream.addresses.join(", "),
        upstream
            .protocol
            .clone()
            .unwrap_or_else(|| "http1".to_owned()),
    ];

    if upstream.tls.is_some() {
        parts.push("with TLS".to_owned());
    }

    if let Some(path) = upstream
        .health
        .as_ref()
        .and_then(|health| health.path.as_deref())
    {
        parts.push(format!("probing {path}"));
    }

    if upstream.trust_muru_headers {
        parts.push("trusting X-Muru headers".to_owned());
    }

    parts.join(", ")
}

/// Section 4.12: a host's or route's error pages and override, whose
/// files must exist, so a missing page is refused here rather than by the
/// edge when the snapshot reaches it. muructl apply has made a relative
/// file absolute, from the applied file's directory (issue 778).
fn check_error_tables(
    pages: &BTreeMap<String, muru_config::ErrorPage>,
    override_: Option<&muru_config::ErrorOverride>,
) -> Result<(), String> {
    muru_config::check_error_pages(pages, false)?;

    for (key, page) in pages {
        if let Some(file) = &page.file
            && !Path::new(file).is_file()
        {
            return Err(format!("error_pages: {key}: {file} is not a file"));
        }
    }

    if let Some(table) = override_ {
        muru_config::check_error_override(table)?;
    }

    Ok(())
}

/// A traffic policy in words, for plans and events: the shares, the
/// stickiness and the key.
pub fn describe_traffic(traffic: Option<&muru_config::Traffic>) -> String {
    let Some(traffic) = traffic else {
        return "every request to the serving release".to_owned();
    };
    let mut parts: Vec<String> = traffic
        .split
        .iter()
        .map(|(release, percent)| format!("{release} {percent}%"))
        .collect();

    if parts.is_empty() && traffic.classes.is_empty() {
        parts.push("no shares".to_owned());
    }

    parts.extend(
        traffic
            .classes
            .iter()
            .map(|(class, release)| format!("{class} to {release}")),
    );

    if traffic.sticky == Some(true) {
        parts.push("sticky".to_owned());
    }

    if let Some(key) = &traffic.hash_key {
        parts.push(format!("by {key}"));
    }

    parts.join(", ")
}

/// With prune, routes, hosts, releases and applications in desired state
/// that the document does not declare go, in that order. Whether anything
/// that stays still names one of them is checked once the plan is whole
/// (`references::left_naming_removed`).
fn plan_removals(
    store: &Store,
    document: &Document,
    reach: &dyn Fn(crate::deployments::Kind, &str) -> bool,
    plan: &mut Plan,
) {
    use crate::deployments::Kind;

    for route in store.routes().unwrap_or_default() {
        let declared = document
            .route
            .iter()
            .any(|candidate| candidate.host == route.host && candidate.key() == route.key());

        if !declared
            && reach(
                Kind::Route,
                &crate::deployments::route_key(&route.host, &route.key()),
            )
        {
            plan.changes.push(Change {
                action: Action::RemoveRoute {
                    path: route.key(),
                    host: route.host,
                },
                detail: "not declared".to_owned(),
            });
        }
    }

    for (name, _) in store.hosts().unwrap_or_default() {
        if !document.host.contains_key(&name) && reach(Kind::Host, &name) {
            plan.changes.push(Change {
                action: Action::RemoveHost { name },
                detail: "not declared".to_owned(),
            });
        }
    }

    for (_, class) in store.client_classes().unwrap_or_default() {
        if !document
            .client_class
            .iter()
            .any(|declared| declared.name == class.name)
            && reach(Kind::ClientClass, &class.name)
        {
            plan.changes.push(Change {
                action: Action::RemoveClientClass { name: class.name },
                detail: "not declared".to_owned(),
            });
        }
    }

    for filter in store.request_filters().unwrap_or_default() {
        if !document
            .request_filter
            .iter()
            .any(|declared| declared.name == filter.name)
            && reach(Kind::RequestFilter, &filter.name)
        {
            plan.changes.push(Change {
                action: Action::RemoveRequestFilter { name: filter.name },
                detail: "not declared".to_owned(),
            });
        }
    }

    for (name, _) in store.rate_limits().unwrap_or_default() {
        if !document.rate_limit.contains_key(&name) && reach(Kind::RateLimit, &name) {
            plan.changes.push(Change {
                action: Action::RemoveRateLimit { name },
                detail: "not declared".to_owned(),
            });
        }
    }

    for (name, _) in store.upstreams().unwrap_or_default() {
        if !document.upstream.contains_key(&name) && reach(Kind::Upstream, &name) {
            plan.changes.push(Change {
                action: Action::RemoveUpstream { name },
                detail: "not declared".to_owned(),
            });
        }
    }

    for stored in store.services().unwrap_or_default() {
        if !document.service.contains_key(&stored.name) && reach(Kind::Service, &stored.name) {
            plan.changes.push(Change {
                action: Action::RemoveService { name: stored.name },
                detail: "not declared; its instances are stopped".to_owned(),
            });
        }
    }

    for (name, _) in store.conditions().unwrap_or_default() {
        if !document.condition.contains_key(&name) && reach(Kind::Condition, &name) {
            plan.changes.push(Change {
                action: Action::RemoveCondition { name },
                detail: "not declared".to_owned(),
            });
        }
    }

    let (schedules, _) = schedule_overlays(document);

    for (name, _) in store.overlays().unwrap_or_default() {
        if !document.overlay.contains_key(&name)
            && !schedules.contains_key(&name)
            && !crate::overlays::is_temporary(&name)
            && reach(Kind::Overlay, &name)
        {
            plan.changes.push(Change {
                action: Action::RemoveOverlay { name },
                detail: "not declared".to_owned(),
            });
        }
    }

    let Ok(apps) = store.apps() else {
        return;
    };

    for app in apps {
        // An application the prune does not reach is another
        // deployment's, releases and all.

        if !reach(Kind::App, &app.name) {
            continue;
        }

        let declared = document.app.get(&app.name);

        let Ok(releases) = store.releases(Some(&app.name)) else {
            continue;
        };

        for release in releases {
            let kept = declared.is_some_and(|table| table.release.contains_key(&release.id));

            // ADR 0082: a release a rollback restores stays, as prune and
            // remove leave it, and so does the one that serves now when
            // this apply moves traffic away from it, which makes it the
            // rollback release. A later prune takes it once it is neither.

            if !kept
                && declared.is_some()
                && [&app.current, &app.previous].contains(&&Some(release.id.clone()))
            {
                plan.warnings.push(format!(
                    "{}@{} is not declared and stays for now: it serves, or a rollback restores \
                     it, and a later --prune removes it once neither holds",
                    app.name, release.id
                ));
                plan.deferred.push(Change {
                    action: Action::RemoveRelease {
                        app: app.name.clone(),
                        id: release.id.clone(),
                    },
                    detail: format!("{} and not declared", release.state),
                });
                continue;
            }

            if !kept {
                plan.changes.push(Change {
                    action: Action::RemoveRelease {
                        app: app.name.clone(),
                        id: release.id.clone(),
                    },
                    detail: format!("{} and not declared", release.state),
                });
            }
        }

        if declared.is_none() {
            plan.changes.push(Change {
                action: Action::RemoveApp {
                    app: app.name.clone(),
                },
                detail: "not declared".to_owned(),
            });
        }
    }
}

/// The releases a route's traffic names, as (app, release): its split's
/// and its client classes' releases of the route's application, or of a
/// static route's fallback application, leaving out upstreams.
pub fn traffic_releases(route: &RouteTable) -> Vec<(String, String)> {
    let app = if route.app.is_empty() {
        route
            .fallback
            .as_ref()
            .and_then(|fallback| fallback.app.as_deref())
    } else {
        Some(route.app.as_str())
    };

    let (Some(app), Some(traffic)) = (app, &route.traffic) else {
        return Vec::new();
    };

    traffic
        .split
        .keys()
        .chain(traffic.classes.values())
        .filter(|id| !id.starts_with(muru_edge::routing::UPSTREAM_PREFIX))
        .map(|id| (app.to_owned(), id.clone()))
        .collect()
}

/// The releases an overlay names, as (app, release): the pins and splits
/// it gives its routes and their client classes' routes, of each route's
/// application, and its `release_ready` precondition (section 9.10).
/// `route_apps` maps a route's name to its application.
pub fn overlay_releases(
    overlay: &Overlay,
    route_apps: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut named = Vec::new();

    for (route, changes) in &overlay.routes {
        let Some(app) = route_apps.get(route).filter(|app| !app.is_empty()) else {
            continue;
        };

        let mut pending = vec![changes];

        while let Some(changes) = pending.pop() {
            if let Some(traffic) = &changes.traffic {
                let split = traffic.split.iter().flat_map(|split| split.keys());
                named.extend(
                    traffic
                        .pin
                        .iter()
                        .chain(split)
                        .filter(|id| !id.starts_with(muru_edge::routing::UPSTREAM_PREFIX))
                        .map(|id| (app.clone(), id.clone())),
                );
            }

            pending.extend(
                changes
                    .client_routes
                    .iter()
                    .flat_map(|routes| routes.values()),
            );
        }
    }

    if let Some(ready) = overlay
        .preconditions
        .as_ref()
        .and_then(|preconditions| preconditions.release_ready.as_deref())
    {
        named.extend(precondition_release(ready, overlay, route_apps));
    }

    named
}

/// What an apply's commit phase did (section 10.10).
#[derive(Debug, Default)]
pub struct Committed {
    /// Each change's outcome, by its place in the plan: none for a
    /// change of another phase, and "serving" for a release made to
    /// serve, which the caller says more of.
    pub outcomes: Vec<Option<String>>,
    /// The releases that now serve, as (app, release, the release each
    /// takes over from).
    pub promoted: Vec<(String, String, Option<String>)>,
    /// The events the writes make, as (type, subject, message), to emit
    /// at notice level once they are made.
    pub events: Vec<(&'static str, String, String)>,
    /// Why the edge did not take the snapshot that followed, if it did
    /// not.
    pub snapshot_error: Option<String>,
}

/// Write the commit phase's changes of a plan in one transaction: all of
/// them, or, when one fails, none, with the change that failed and why.
pub fn commit(store: &Store, changes: &[Change]) -> Result<Committed, String> {
    let routes = store.routes().map_err(|error| error.to_string())?;
    let mut committed = Committed::default();

    for change in changes {
        if let Action::PutRoute { route, .. } = &change.action {
            let before = routes
                .iter()
                .find(|stored| stored.host == route.host && stored.key() == route.key())
                .and_then(|stored| stored.traffic.as_ref());

            // Section 9.4: a changed policy is an event of its own.

            if before != route.traffic.as_ref() {
                committed.events.push((
                    "traffic_policy.changed",
                    format!("route {} {}", route.host, route.key()),
                    describe_traffic(route.traffic.as_ref()),
                ));
            }
        }

        if let Some((app, id)) = change.action.serves() {
            let previous = store.app(app).ok().and_then(|app| app.current);
            committed
                .promoted
                .push((app.to_owned(), id.to_owned(), previous));
        }
    }

    let promoted = &committed.promoted;
    let outcomes = store
        .transaction(|writes| {
            changes
                .iter()
                .map(|change| {
                    write(writes, &change.action, promoted)
                        .map_err(|error| anyhow::anyhow!("{}: {error}", change.subject()))
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })
        .map_err(|error| format!("{error:#}"))?;
    committed.outcomes = outcomes;
    Ok(committed)
}

/// Write one change of the commit phase in its transaction, and say what
/// the report shows of it; none for a change of another phase.
fn write(
    writes: &Writes,
    action: &Action,
    promoted: &[(String, String, Option<String>)],
) -> Result<Option<String>, StoreError> {
    let made = |new: bool| if new { "created" } else { "updated" };

    let outcome = match action {
        Action::SetAppAccessLog { app, access_log } => {
            writes.set_app_access_log(app, access_log).map(|()| "set")?
        }
        Action::SetAppSettings { app, settings } => {
            writes.set_app_settings(app, settings)?;
            writes.mark_settings_applied(app).map(|()| "set")?
        }
        Action::PutHost { name, host, new } => writes.put_host(name, host).map(|()| made(*new))?,
        Action::RemoveHost { name } => writes.delete_host(name).map(|()| "removed")?,
        Action::PutRoute { route, new } => writes.put_route(route).map(|()| made(*new))?,
        Action::RemoveRoute { host, path } => {
            writes.delete_route(host, path).map(|()| "removed")?
        }
        Action::PutUpstream {
            name,
            upstream,
            new,
        } => writes.put_upstream(name, upstream).map(|()| made(*new))?,
        Action::RemoveUpstream { name } => writes.delete_upstream(name).map(|()| "removed")?,
        Action::PutService { name, service, new } => {
            writes.put_service(name, service).map(|()| made(*new))?
        }
        Action::RemoveService { name } => writes.delete_service(name).map(|()| "removed")?,
        Action::PutOverlay {
            name,
            overlay,
            new,
            cleared,
        } => {
            writes.put_overlay(name, overlay)?;

            let Some(cleared) = cleared else {
                return Ok(Some(made(*new).to_owned()));
            };

            writes.clear_overlay_hold(name)?;
            return Ok(Some(format!("{}; {cleared}", made(*new))));
        }
        Action::RemoveOverlay { name } => writes.delete_overlay(name).map(|()| "removed")?,
        Action::PutCondition {
            name,
            condition,
            new,
        } => writes.put_condition(name, condition).map(|()| made(*new))?,
        Action::RemoveCondition { name } => writes.delete_condition(name).map(|()| "removed")?,
        Action::PutClientClass {
            class,
            position,
            new,
        } => writes
            .put_client_class(class, *position)
            .map(|()| made(*new))?,
        Action::RemoveClientClass { name } => {
            writes.delete_client_class(name).map(|()| "removed")?
        }
        Action::PutRequestFilter { filter, new } => {
            writes.put_request_filter(filter).map(|()| made(*new))?
        }
        Action::RemoveRequestFilter { name } => {
            writes.delete_request_filter(name).map(|()| "removed")?
        }
        Action::PutRateLimit { name, limit, new } => {
            writes.put_rate_limit(name, limit).map(|()| made(*new))?
        }
        Action::RemoveRateLimit { name } => writes.delete_rate_limit(name).map(|()| "removed")?,
        _ => {
            let Some((app, id)) = action.serves() else {
                return Ok(None);
            };

            let previous = promoted
                .iter()
                .find(|(serving, release, _)| serving == app && release == id)
                .and_then(|(_, _, previous)| previous.as_deref());
            writes.set_app_releases(app, Some(id), previous)?;
            writes.set_serving_origin(app, crate::model::ServingSetBy::Apply)?;
            "serving"
        }
    };

    Ok(Some(outcome.to_owned()))
}

/// What a route that is not static sends its requests to, as a plan's
/// line says it: the application, or the upstream.
fn route_target(route: &muru_config::Route) -> String {
    if route.upstream.is_empty() {
        route.app.clone()
    } else {
        format!("upstream {}", route.upstream)
    }
}

/// What serves a static route, as a plan's line says it and the route
/// list does: the directory, then what takes a request no file answers.
fn describe_static_route(directory: &str, route: &muru_config::Route) -> String {
    let fallback = route.fallback.as_ref();

    match (
        fallback.and_then(|fallback| fallback.app.as_deref()),
        fallback.and_then(|fallback| fallback.upstream.as_deref()),
    ) {
        (Some(app), _) => format!("static {directory}, else {app}"),
        (None, Some(upstream)) => format!("static {directory}, else upstream {upstream}"),
        (None, None) => format!("static {directory}"),
    }
}

/// Desired state as a document: each application with the release that
/// serves it, which its `serving` names, and the releases its routes'
/// traffic names, and the hosts and routes. Applying it back changes
/// nothing.
pub fn export(store: &Store, app: Option<&str>) -> Result<Document, StoreError> {
    let apps = match app {
        Some(name) => vec![store.app(name)?],
        None => store.apps()?,
    };

    let mut document = Document::default();

    for app in apps {
        let mut table = AppTable {
            serving: app.current.clone(),
            user: app.user.clone(),
            group: app.group.clone(),
            umask: app.umask.clone(),
            priority: (app.priority != 0).then_some(app.priority),
            access_log: app.access_log.access_log.clone(),
            access_log_exclude: app.access_log.access_log_exclude.clone(),
            data_dir: app.data_dir.clone(),
            media_dir: app.media_dir.clone(),
            uploads_dir: app.uploads_dir.clone(),
            places: app.places.clone(),
            vars: app.vars.clone(),
            ..AppTable::default()
        };
        app.settings.write_table(&mut table);

        if let Some(current) = &app.current {
            let release = store.release(&app.name, current)?;
            table
                .release
                .insert(current.clone(), table_from(&release.spec));
        }

        document.app.insert(app.name, table);
    }

    // Hosts and routes are node-wide; with one application asked for,
    // only the routes to it, a static route falling back to it among
    // them (issue 918), and their hosts are written.

    let routes = store.routes()?;
    let hosts = store.hosts()?;

    for route in routes {
        if app.is_none_or(|name| route.serves_app(name)) {
            document.route.push(route);
        }
    }

    // A release a route's traffic names is written too, or the file
    // would not apply; where it is applied, `serving` leaves it held.

    let named: BTreeSet<(String, String)> =
        document.route.iter().flat_map(traffic_releases).collect();

    for (name, id) in named {
        let Some(table) = document.app.get_mut(&name) else {
            continue;
        };

        if !table.release.contains_key(&id)
            && let Ok(release) = store.release(&name, &id)
        {
            table.release.insert(id, table_from(&release.spec));
        }
    }

    for (name, host) in hosts {
        let routed = document.route.iter().any(|route| route.host == name);

        if app.is_none() || routed {
            document.host.insert(name, host);
        }
    }

    // Upstreams are node-wide too; with one application asked for, those
    // its routes name come along.

    for (name, upstream) in store.upstreams()? {
        let share = format!("{}{name}", muru_edge::routing::UPSTREAM_PREFIX);
        let named = document.route.iter().any(|route| {
            route.upstream == name
                || route
                    .fallback
                    .as_ref()
                    .is_some_and(|fallback| fallback.upstream.as_deref() == Some(&name))
                || route
                    .traffic
                    .as_ref()
                    .is_some_and(|traffic| traffic.split.contains_key(&share))
                || route
                    .auth
                    .as_ref()
                    .is_some_and(|auth| auth.upstream == name)
        });

        if app.is_none() || named {
            document.upstream.insert(name, upstream);
        }
    }

    // Services are the node's and belong to no application.

    if app.is_none() {
        for stored in store.services()? {
            document.service.insert(stored.name, stored.service);
        }
    }

    // Applied client classes and rate limits (sections 4.14 and 4.15),
    // in their order; with one application asked for, the limits its
    // hosts and routes draw from and the classes they, its worker groups
    // and those limits name.

    let limits: Vec<(String, muru_config::RateLimit)> = store
        .rate_limits()?
        .into_iter()
        .filter(|(name, _)| {
            app.is_none()
                || document
                    .route
                    .iter()
                    .any(|route| route.rate_limits.contains(name))
                || document
                    .host
                    .values()
                    .any(|host| host.rate_limits.contains(name))
        })
        .collect();
    let mut named: BTreeSet<&str> = BTreeSet::new();

    for route in &document.route {
        named.extend(route.classes().iter().map(String::as_str));
        named.extend(
            route
                .traffic
                .iter()
                .flat_map(|traffic| traffic.classes.keys().map(String::as_str)),
        );
    }

    for table in document.app.values() {
        for release in table.release.values() {
            for group in release.groups.values() {
                named.extend(
                    group
                        .matches
                        .iter()
                        .flat_map(|matches| matches.client_class.iter().map(String::as_str)),
                );
            }
        }
    }

    for (_, limit) in &limits {
        named.extend(
            limit
                .matches
                .iter()
                .flat_map(|matches| matches.client_class.iter().map(String::as_str)),
        );
    }

    let classes: Vec<muru_config::ClientClass> = store
        .client_classes()?
        .into_iter()
        .map(|(_, class)| class)
        .filter(|class| app.is_none() || named.contains(class.name.as_str()))
        .collect();
    document.client_class = classes;

    // Applied request filters (section 11.2), with one application asked
    // for those that its lists and its hosts' come to name.

    let filters = store.request_filters()?;
    let mut waiting: Vec<String> = document
        .app
        .values()
        .flat_map(|app| {
            app.access_log
                .iter()
                .flat_map(muru_config::FilterNames::list)
                .chain(&app.access_log_exclude)
        })
        .chain(document.host.values().flat_map(|host| {
            host.access_log
                .iter()
                .flat_map(muru_config::FilterNames::list)
                .chain(&host.access_log_exclude)
        }))
        .cloned()
        .collect();
    let mut wanted: BTreeSet<String> = BTreeSet::new();

    while let Some(name) = waiting.pop() {
        if let Some(filter) = filters.iter().find(|filter| filter.name == name)
            && wanted.insert(name)
        {
            waiting.extend(
                [&filter.any_of, &filter.all_of, &filter.none_of]
                    .into_iter()
                    .flatten()
                    .flat_map(|names| names.list().to_vec()),
            );
        }
    }

    document.request_filter = filters
        .into_iter()
        .filter(|filter| app.is_none() || wanted.contains(&filter.name))
        .collect();
    document.rate_limit = limits.into_iter().collect();

    // Overlays (section 9.10): schedules go back to their applications'
    // tables, and with one application asked for, only the overlays that
    // change it or its routes come along. Those muructl scale made are
    // not configuration.

    for (name, overlay) in store.overlays()? {
        if crate::overlays::is_temporary(&name) {
            continue;
        }

        if let Some((owner, schedule)) =
            muru_config::CapacitySchedule::from_overlay(&name, &overlay)
        {
            if let Some(table) = document.app.get_mut(&owner) {
                table.schedule.push(schedule);
            }

            continue;
        }

        let relevant = app.is_none_or(|app| {
            overlay.apps.contains_key(app)
                || overlay.routes.keys().any(|route| {
                    document
                        .route
                        .iter()
                        .any(|declared| declared.name.as_deref() == Some(route))
                })
        });

        if relevant {
            document.overlay.insert(name, overlay);
        }
    }

    // Named conditions (section 9.10) belong to no application, so come
    // along whole only when none is asked for.

    if app.is_none() {
        document.condition = store.conditions()?.into_iter().collect();
    }

    Ok(document)
}

/// Section 10.4: write each rollout under way in an exported document as
/// where it stands: its candidate declared beside the baseline, and each
/// of the application's routes splitting traffic between them at the
/// candidate's share in force, the baseline taking what the other shares
/// leave, so the file gives the same split whichever release serves.
pub fn resolve_rollouts(store: &Store, document: &mut Document) -> Result<(), StoreError> {
    for rollout in store.rollouts(None)? {
        let Some(table) = document.app.get_mut(&rollout.app) else {
            continue;
        };

        if !rollout.state.is_active() {
            continue;
        }

        for id in [&rollout.baseline, &rollout.candidate] {
            if !table.release.contains_key(id) {
                let release = store.release(&rollout.app, id)?;
                table.release.insert(id.clone(), table_from(&release.spec));
            }
        }

        for route in document
            .route
            .iter_mut()
            .filter(|route| route.app == rollout.app)
        {
            let traffic = route.traffic.get_or_insert_with(Default::default);
            traffic
                .split
                .insert(rollout.candidate.clone(), rollout.percent().min(100));

            if !traffic.split.contains_key(&rollout.baseline) {
                let named: u32 = traffic.split.values().sum();
                traffic
                    .split
                    .insert(rollout.baseline.clone(), 100u32.saturating_sub(named));
            }
        }
    }

    Ok(())
}

/// Section 9.10: turn an exported document into the effective one, its
/// routes as the active overlays leave them and without the overlays,
/// and say what each sets that is in force, for `app` alone when given.
pub fn make_effective(
    store: &Store,
    document: &mut Document,
    app: Option<&str>,
) -> Result<Vec<String>, StoreError> {
    let overlays = store.overlays()?;
    let states = store.overlay_states()?;
    let active = crate::overlays::ordered(&overlays, &states);
    let maintenance: BTreeSet<String> = store
        .maintenance()?
        .into_iter()
        .map(|(app, _)| app)
        .collect();
    let routes = store.routes()?;
    let attributions = crate::overlays::attribute(&routes, &maintenance, &active);
    crate::overlays::apply_routes(&mut document.route, &active);
    document.overlay.clear();

    // With one application asked for, only what is about it or its
    // routes.

    let Some(app) = app else {
        return Ok(attributions);
    };

    let subjects: Vec<String> = routes
        .iter()
        .filter(|route| route.app == app)
        .filter_map(|route| route.name.as_ref().map(|name| format!("route {name}: ")))
        .chain([format!("app {app}: ")])
        .collect();
    Ok(attributions
        .into_iter()
        .filter(|line| subjects.iter().any(|subject| line.starts_with(subject)))
        .collect())
}

/// A host for the report: its names, and whether it has TLS.
fn describe_host(host: &VirtualHost) -> String {
    let mut parts = vec![if host.names.is_empty() {
        "no names".to_owned()
    } else {
        host.names.join(", ")
    }];

    if host.tls.is_some() {
        parts.push("with TLS".to_owned());
    }

    if host.default {
        parts.push("default".to_owned());
    }

    parts.join(", ")
}

/// The sub-tables of a declared release (`muructl apply`), which take
/// precedence over the source's own [tool.muru] table; a deploy gives
/// none.
#[derive(Default, Clone, Copy)]
pub struct Tables<'a> {
    /// Worker groups (section 7.1).
    pub groups: Option<&'a BTreeMap<String, GroupTable>>,
    /// Mounts (section 6.7).
    pub mounts: Option<&'a BTreeMap<String, MountTable>>,
    /// The release's own directories of files (section 4.9).
    pub static_dirs: Option<&'a [muru_config::StaticDir]>,
    /// The release's rules for some of its requests (section 4.6).
    pub requests: Option<&'a [muru_config::RequestRule]>,
    /// The release's rewrite rules (section 4.23).
    pub rewrite: Option<&'a [muru_config::RewriteRule]>,
    /// Logging (section 11.4).
    pub logging: Option<&'a muru_config::Logging>,
    /// Scaling (section 7.2).
    pub scaling: Option<&'a muru_config::Scaling>,
    /// Error pages (section 4.12).
    pub error_pages: Option<&'a BTreeMap<String, muru_config::ErrorPage>>,
    /// The error override (section 4.12).
    pub error_override: Option<&'a muru_config::ErrorOverride>,
    /// Maintenance exemptions (section 4.12).
    pub maintenance: Option<&'a muru_config::Maintenance>,
    /// Commands (section 9.12).
    pub commands: Option<&'a BTreeMap<String, muru_config::CommandTable>>,
    /// The release's services, which replace the source's own.
    pub services: Option<&'a BTreeMap<String, muru_config::Service>>,
    /// Instrumentation modules (section 6.15).
    pub instrumentation: Option<&'a [muru_config::Instrumentation]>,
    /// The modules the host imports after the entrypoint (section 6.1).
    pub preload_modules: Option<&'a [String]>,
    /// Whether imports are deferred with unwrapt (section 6.17).
    pub lazy_imports: Option<bool>,
    /// Whether the host records its imports (section 6.18).
    pub import_report: Option<bool>,
    /// The release's own limits on the requests it serves (section
    /// 4.6): `max_body_size` and the request timeouts of `timeouts`.
    pub limits: Option<muru_config::RequestLimitSettings>,
    /// Whether the request is a declared release's table rather than a
    /// deploy's flags, which names its layer (section 3.3).
    pub declared: bool,
}

/// A worker group's match as the edge compares it (ADR 0033).
pub struct GroupMatchSpec {
    /// The client classes it takes, every class when empty.
    pub client_class: Vec<String>,
    /// The hosts it takes, normalized, every host when empty.
    pub host: Vec<String>,
    /// The methods it takes, in upper case, every method when empty.
    pub method: Vec<String>,
}

/// Check a worker group's name and the names its match gives (ADR
/// 0033): hosts are compared as the host tables hold them, with no
/// wildcard, and methods in upper case. muructl run checks a project's
/// groups with this too, so a project that runs there deploys.
pub fn group_match(name: &str, group: &muru_config::Group) -> Result<GroupMatchSpec, String> {
    muru_config::check_group_name(name)?;
    muru_config::check_group_match(group.matches.as_ref())
        .map_err(|error| format!("worker group {name}: {error}"))?;
    muru_config::check_group_paths(&group.paths)
        .map_err(|error| format!("worker group {name}: {error}"))?;
    let matches = group.matches.clone().unwrap_or_default();
    let mut host = Vec::new();

    for given in &matches.host {
        let normalized = muru_edge::routing::normalize(given).into_owned();

        if normalized.is_empty() || normalized.contains('*') || normalized.contains('/') {
            return Err(format!(
                "worker group {name}: match.host {given:?} is not a host name"
            ));
        }

        host.push(normalized);
    }

    let mut method = Vec::new();

    for given in &matches.method {
        let token = given.trim().to_ascii_uppercase();

        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return Err(format!(
                "worker group {name}: match.method {given:?} is not a method"
            ));
        }

        method.push(token);
    }

    Ok(GroupMatchSpec {
        client_class: matches.client_class,
        host,
        method,
    })
}

/// Check a release's worker groups and mounts as their tables give them
/// (sections 6.7 and 7.1, ADR 0033): each on its own, then against each
/// other. muructl run checks a project's tables with this too, so a
/// project that runs there deploys; the checks that need the release's
/// other settings stay with resolving them.
pub fn check_groups_and_mounts(
    groups: &BTreeMap<String, muru_config::Group>,
    mounts: &BTreeMap<String, muru_config::Mount>,
) -> Result<(), String> {
    let mut matched = Vec::new();

    for (name, group) in groups {
        let spec = group_match(name, group)?;

        if group.paths.is_empty() && group.matches.is_none() {
            return Err(format!("worker group {name} has no paths and no match"));
        }

        if let Some(path) = group.paths.iter().find(|path| !path.starts_with('/')) {
            return Err(format!(
                "worker group {name}: {path:?} does not start with /"
            ));
        }

        for path in &group.paths {
            muru_common::paths::check_text(path)
                .map_err(|error| format!("worker group {name}: {error}"))?;
        }

        if group.processes == Some(0) {
            return Err(format!("worker group {name} has no processes"));
        }

        if group
            .scaling
            .as_ref()
            .is_some_and(|scaling| scaling.host_idle_timeout.is_some())
        {
            return Err(format!(
                "worker group {name}: host_idle_timeout belongs in the release's own scaling table"
            ));
        }

        muru_config::check_group_timeouts(group.timeouts.as_ref())
            .map_err(|error| format!("worker group {name}: {error}"))?;
        matched.push((name, group, spec));
    }

    // Two groups asking the same of the same path cannot be ordered, so
    // they are refused; groups asking different things of a path are
    // ranked by how much they ask.

    for (index, (name, group, spec)) in matched.iter().enumerate() {
        for (other_name, other, other_spec) in &matched[index + 1..] {
            let overlap = |mine: &[String], theirs: &[String]| {
                (mine.is_empty() && theirs.is_empty())
                    || mine.iter().any(|value| theirs.contains(value))
            };
            let shared = group_prefixes(&group.paths)
                .into_iter()
                .find(|prefix| group_prefixes(&other.paths).contains(prefix));

            if let Some(path) = shared
                && overlap(&spec.client_class, &other_spec.client_class)
                && overlap(&spec.host, &other_spec.host)
                && overlap(&spec.method, &other_spec.method)
            {
                return Err(format!(
                    "worker groups {name} and {other_name} ask the same of {path}"
                ));
            }
        }
    }

    // Each mount has a name, a path below / and an entrypoint, and no two
    // share a path; a gRPC mount is reached by service name, not path.

    let mut paths: Vec<(&String, String)> = Vec::new();

    for (name, mount) in mounts {
        muru_config::check_mount_name(name)?;
        let grpc = mount.interface == Some(muru_config::Interface::Grpc);

        if grpc && !mount.path.is_empty() {
            return Err(format!(
                "mount {name}: a gRPC mount has no path; its calls are matched by service name"
            ));
        }

        if !grpc && (!mount.path.starts_with('/') || mount.path == "/") {
            return Err(format!(
                "mount {name}: {:?} is not a path below /",
                mount.path
            ));
        }

        muru_common::paths::check_text(&mount.path)
            .map_err(|error| format!("mount {name}: {error}"))?;

        if mount.entrypoint.is_empty() || !mount.entrypoint.contains(':') {
            return Err(format!(
                "mount {name}: the entrypoint must be module:callable"
            ));
        }

        let path = mount.path.trim_end_matches('/').to_owned();

        if !grpc && paths.iter().any(|(_, other)| *other == path) {
            return Err(format!("mount {name}: another mount has the path {path}"));
        }

        muru_config::check_mount_limits(
            mount.concurrency,
            mount.max_connections,
            mount.interface,
            mount.threads,
            mount.handoff,
        )
        .map_err(|error| format!("mount {name}: {error}"))?;
        muru_config::check_mount_threads(mount.threads, mount.interface, mount.handoff)
            .map_err(|error| format!("mount {name}: {error}"))?;
        muru_config::check_handoff(mount.handoff, mount.interface)
            .map_err(|error| format!("mount {name}: {error}"))?;
        paths.push((name, path));
    }

    // A group's workers serve the mounts it lists and the default mount;
    // its paths must lie within them, so a request it claims never
    // reaches a worker without the request's mount.

    for (name, group, _) in &matched {
        if group.mounts.is_empty() {
            continue;
        }

        for mount in &group.mounts {
            if !mounts.contains_key(mount) {
                return Err(format!("worker group {name}: no mount named {mount}"));
            }
        }

        for (mount, path) in &paths {
            if group.mounts.contains(mount) || path.is_empty() {
                continue;
            }

            for prefix in group_prefixes(&group.paths) {
                // A path some request could have under both the group's
                // pattern and the mount's prefix.

                let meets = muru_common::patterns::Pattern::parse(&prefix)
                    .is_ok_and(|pattern| pattern.meets(path));

                if meets {
                    return Err(format!(
                        "worker group {name}: its path {prefix} reaches mount {mount} at {path}, which it does not serve"
                    ));
                }
            }
        }
    }

    Ok(())
}

/// A group's paths as the edge matches them: patterns without a
/// trailing slash, and `/` alone for a group that claims every path. A
/// path that is no pattern, which the check before this one refuses, is
/// left as written.
fn group_prefixes(paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        return vec!["/".to_owned()];
    }

    paths
        .iter()
        .map(|path| {
            muru_common::patterns::Pattern::parse(path)
                .map_or_else(|_| path.clone(), |pattern| pattern.text())
        })
        .collect()
}

/// The keys a Python logging table sets, as `deployment show --effective`
/// names them (`logging.python.level`, `logging.python.loggers.NAME`,
/// `logging.python.warnings.N`), in the order of `PythonLogging::layered`,
/// each with whether `over` sets it rather than `under`. Warnings are
/// numbered across both, `under`'s first.
pub fn logging_keys(
    under: &muru_config::PythonLogging,
    over: &muru_config::PythonLogging,
) -> Vec<(String, bool)> {
    let mut keys = Vec::new();

    for (key, under_sets, over_sets) in [
        ("level", under.level.is_some(), over.level.is_some()),
        ("format", under.format.is_some(), over.format.is_some()),
        (
            "capture_warnings",
            under.capture_warnings.is_some(),
            over.capture_warnings.is_some(),
        ),
    ] {
        if under_sets || over_sets {
            keys.push((format!("logging.python.{key}"), over_sets));
        }
    }

    let names: BTreeSet<&String> = under.loggers.keys().chain(over.loggers.keys()).collect();

    for name in names {
        keys.push((
            format!("logging.python.loggers.{name}"),
            over.loggers.contains_key(name),
        ));
    }

    let warnings = under
        .warnings
        .iter()
        .map(|_| false)
        .chain(over.warnings.iter().map(|_| true));

    for (index, from_over) in warnings.enumerate() {
        keys.push((format!("logging.python.warnings.{index}"), from_over));
    }

    keys
}

/// A Python logging key's value as `deployment show --effective` writes it,
/// for a key `logging_keys` names.
fn logging_value(logging: &muru_config::PythonLogging, key: &str) -> String {
    let key = key.strip_prefix("logging.python.").unwrap_or(key);

    match key {
        "level" => logging.level.map(|level| level.as_str().to_owned()),
        "format" => logging.format.clone(),
        "capture_warnings" => logging.capture_warnings.map(|on| on.to_string()),
        _ => key
            .strip_prefix("loggers.")
            .and_then(|name| logging.loggers.get(name))
            .map(|level| level.as_str().to_owned())
            .or_else(|| {
                key.strip_prefix("warnings.")
                    .and_then(|index| index.parse::<usize>().ok())
                    .and_then(|index| logging.warnings.get(index).cloned())
            }),
    }
    .unwrap_or_default()
}

/// A key `logging_keys` names over the daemon's table as the release
/// recorded it: a warning is numbered among the release's own, past the
/// daemon's `before`.
fn own_logging_key(key: &str, before: usize) -> String {
    key.strip_prefix("logging.python.warnings.")
        .and_then(|index| index.parse::<usize>().ok())
        .map_or_else(
            || key.to_owned(),
            |index| format!("logging.python.warnings.{}", index.saturating_sub(before)),
        )
}

/// Section 11.4: the Python logging defaults each release of an exported
/// document starts its host with, the daemon's `[logging.python]` under
/// the release's own, a line a key with the layer it comes from, for
/// `deployment show --effective`.
pub fn logging_layers(
    store: &Store,
    document: &Document,
    daemon: &muru_config::PythonLogging,
) -> Result<Vec<String>, StoreError> {
    let mut lines = Vec::new();

    for (app, table) in &document.app {
        for id in table.release.keys() {
            let spec = store.release(app, id)?.spec;

            if spec.http.is_some() {
                continue;
            }

            let merged = daemon.layered(&spec.logging);

            for (key, from_release) in logging_keys(daemon, &spec.logging) {
                let layer = if from_release {
                    let own = own_logging_key(&key, daemon.warnings.len());
                    spec.layers
                        .0
                        .get(&own)
                        .map_or("not recorded", String::as_str)
                } else {
                    "daemon configuration"
                };

                lines.push(format!(
                    "{app}@{id}: {key} = {} ({layer})",
                    logging_value(&merged, &key)
                ));
            }
        }
    }

    Ok(lines)
}

/// Section 3.3: the layer a release setting came from, the first of
/// the request and the source's [tool.muru] table that gives it, else
/// the default. The application's settings are laid under the request
/// before it is resolved and named after (issue 899).
fn layer(given: bool, table: bool, declared: bool) -> &'static str {
    match (given, table) {
        (true, _) if declared => "the release table",
        (true, _) => "deploy flags",
        (_, true) => "[tool.muru]",
        _ => "default",
    }
}

/// Section 13.1: a release's worker processes when nothing sets them.
pub const DEFAULT_PROCESSES: u32 = 1;
/// Its application threads in each worker.
pub const DEFAULT_THREADS: u32 = 4;
/// Its threads for synchronous code called from an ASGI application.
pub const DEFAULT_SYNC_THREADS: u32 = 8;
/// The requests an ASGI worker's event loop takes at once.
pub const DEFAULT_CONCURRENCY: u32 = 1000;

/// Resolve a declared release as an apply does: from its table and the
/// source's own settings, never from an earlier release, so that a file
/// means the same thing wherever it is applied.
pub fn resolve_declared(
    app: &str,
    table: &ReleaseTable,
    settings: &crate::app_settings::AppSettings,
    source: &str,
    provisioning: &crate::provision::Provisioning,
) -> Result<ReleaseSpec, String> {
    // Section 4.6: the limits the release sets on the requests it
    // serves, which no deploy flag carries.

    let served = muru_config::check_served_limits(
        table.max_body_size.as_deref(),
        table.timeouts.as_ref(),
        table.websocket_max_message_size.as_deref(),
    )?;

    let tables = Tables {
        limits: (!served.is_empty()).then_some(served),
        groups: (!table.groups.is_empty()).then_some(&table.groups),
        mounts: (!table.mounts.is_empty()).then_some(&table.mounts),
        static_dirs: (!table.static_dirs.is_empty()).then_some(&table.static_dirs[..]),
        requests: (!table.requests.is_empty()).then_some(&table.requests[..]),
        rewrite: (!table.rewrite.is_empty()).then_some(&table.rewrite[..]),
        logging: table.logging.as_ref(),
        scaling: table.scaling.as_ref(),
        error_pages: (!table.error_pages.is_empty()).then_some(&table.error_pages),
        error_override: table.error_override.as_ref(),
        maintenance: table.maintenance.as_ref(),
        commands: (!table.commands.is_empty()).then_some(&table.commands),
        services: (!table.services.is_empty()).then_some(&table.services),
        instrumentation: table.instrumentation.as_deref(),
        preload_modules: table.preload_modules.as_deref(),
        lazy_imports: table.lazy_imports,
        import_report: table.import_report,
        declared: true,
    };

    crate::app_settings::resolve(
        &request_from(app, table, source),
        settings,
        &tables,
        provisioning,
    )
}

/// Resolve a deploy request into a release spec: the request's settings,
/// then the source's [tool.muru] table, then the defaults of section
/// 13.1, and never an earlier release (issue 861). Every setting a deploy flag can
/// set layers that way; the tables (groups, mounts, logging, scaling and
/// error pages) come from the source alone, and the environment layers
/// by name (section 3.3). The request's metadata is checked and kept as
/// given (section 9.14).
pub fn resolve_spec(
    request: &pb::DeployRequest,
    tables: &Tables<'_>,
    provisioning: &crate::provision::Provisioning,
) -> Result<ReleaseSpec, String> {
    let metadata = muru_config::check_metadata(&request.metadata)?;

    // Section 8.8: a source the daemon holds is resolved as the
    // directory it was unpacked into, and the release records its digest.

    if request.stored_source.is_empty() {
        return Ok(ReleaseSpec {
            metadata,
            ..resolve_settings(request, tables, provisioning)?
        });
    }

    if !request.source.is_empty() {
        return Err(format!(
            "a release is given a source directory or a stored source, not both: {} and {}",
            request.source, request.stored_source
        ));
    }

    let Some(sources) = &provisioning.sources else {
        return Err(format!(
            "there is no source store here to hold {}: a stored source is a daemon's",
            request.stored_source
        ));
    };

    let stored = sources.named(&request.app, &request.stored_source)?;
    let resolving = pb::DeployRequest {
        source: stored.path.display().to_string(),
        stored_source: String::new(),
        ..request.clone()
    };

    Ok(ReleaseSpec {
        metadata,
        stored: Some(stored.record.digest),
        ..resolve_settings(&resolving, tables, provisioning)?
    })
}

/// The settings of a deploy request resolved into a release spec, as
/// `resolve_spec` gives it, with no metadata.
fn resolve_settings(
    request: &pb::DeployRequest,
    tables: &Tables<'_>,
    provisioning: &crate::provision::Provisioning,
) -> Result<ReleaseSpec, String> {
    let Tables {
        groups,
        mounts,
        static_dirs,
        logging,
        scaling,
        ..
    } = *tables;
    let source = Path::new(&request.source);

    if !source.is_dir() {
        return Err(format!("{} is not a directory", source.display()));
    }

    let source = source
        .canonicalize()
        .map_err(|error| format!("{}: {error}", request.source))?;

    // Section 9.9: the request's keys checked against its kind; a
    // managed HTTP release has a command instead of an entrypoint and
    // takes nothing from a [tool.muru] table but its build table.

    let kind_table = kind_table_from(request)?;
    muru_config::check_release_kind(&kind_table)?;

    if kind_table.kind == Some(muru_config::ReleaseKind::Http) {
        return resolve_http_spec(request, &kind_table, source, tables, provisioning);
    }

    let table = muru_config::load_project(&source)
        .map_err(|error| error.to_string())?
        .map(|(_, table)| table)
        .unwrap_or_default();

    // Section 4.6: the limits the release sets on the requests it
    // serves, a declared release's own or else the source's table's.

    let served = match tables.limits {
        Some(declared) => declared,
        None => muru_config::check_served_limits(
            table.max_body_size.as_deref(),
            table.timeouts.as_ref(),
            table.websocket_max_message_size.as_deref(),
        )?,
    };

    // The entrypoint from the request replaces the table's with its
    // factory settings, as muructl run does (section 13.1).

    let (entrypoint, from_table) = if !request.entrypoint.is_empty() {
        (request.entrypoint.clone(), false)
    } else if let Some(entrypoint) = table.entrypoint.clone() {
        (entrypoint, true)
    } else {
        return Err(format!(
            "{} has no entrypoint in its [tool.muru] table; give one as module:callable",
            source.display()
        ));
    };

    let factory = match (request.factory, from_table) {
        (Some(true), _) => Some(parse_or(
            &request.factory_phase,
            muru_config::FactoryPhase::Worker,
        )?),
        (Some(false), _) => None,
        (None, true) if table.factory == Some(true) => Some(
            table
                .factory_phase
                .unwrap_or(muru_config::FactoryPhase::Worker),
        ),
        (None, _) => None,
    };

    // Section 8.2: the build table from the flags over the declaration
    // over the source's own, and whether the daemon builds for this
    // release: the mode says so and the source has a lock.

    let build = resolve_build(request, &table, &source, provisioning)?;

    // Section 8.1: the interpreter as given, else the source's own
    // virtualenv, else a request resolved through uv, else the python3
    // on the path; probed, so an
    // interpreter that cannot run Muru fails the deploy here. A release
    // that builds takes a request over the source's virtualenv, since the
    // request says what to build with.

    let (python, interpreter) =
        resolve_interpreter(request, &table, &source, provisioning, build.builds)?;

    // Section 8.2: where bytecode goes, and whether the source already
    // holds bytecode for the interpreter, which a redirected release then
    // runs on instead.

    let bytecode_mode = if request.bytecode.is_empty() {
        table.bytecode.unwrap_or_default()
    } else {
        request
            .bytecode
            .parse()
            .map_err(|error: String| format!("--bytecode {error}"))?
    };
    let bytecode = crate::model::BytecodeSpec {
        mode: bytecode_mode,
        precompiled: interpreter
            .as_ref()
            .filter(|interpreter| !interpreter.cache_tag.is_empty())
            .is_some_and(|interpreter| {
                muru_provision::build::precompiled(&source, &interpreter.cache_tag)
            }),
    };

    // Section 7.1: groups from the declaration, else the source's own
    // table; each takes its sizes from the release's where it is silent.

    let processes = request
        .processes
        .or(table.processes.map(|value| value as u32))
        .unwrap_or(DEFAULT_PROCESSES);
    let threads = request
        .threads
        .or(table.threads.map(|value| value as u32))
        .unwrap_or(DEFAULT_THREADS);
    let sync_threads = request
        .sync_threads
        .or(table.sync_threads.map(|value| value as u32))
        .unwrap_or(DEFAULT_SYNC_THREADS);
    let event_loop = parse_optional(&request.r#loop)
        .map_err(|error| format!("loop: {error}"))?
        .or(table.event_loop)
        .unwrap_or_default();
    let max_queued_requests = table.max_queued_requests.unwrap_or(0) as u64;
    let concurrency = request
        .concurrency
        .or(table.concurrency.map(|value| value as u32))
        .unwrap_or(DEFAULT_CONCURRENCY);
    let groups = groups.unwrap_or(&table.groups);
    let mounts = mounts.unwrap_or(&table.mounts);
    check_groups_and_mounts(groups, mounts)?;

    // Section 7.8: how far a group may move from its count while its
    // workers are swapped.

    let max_surge = request
        .max_surge
        .or(table.max_surge)
        .unwrap_or(muru_config::DEFAULT_MAX_SURGE);
    let max_unavailable = request
        .max_unavailable
        .or(table.max_unavailable)
        .unwrap_or(muru_config::DEFAULT_MAX_UNAVAILABLE);
    muru_config::check_swap(max_surge, max_unavailable)?;

    let mut resolved_groups = Vec::new();

    for (name, group) in groups {
        let GroupMatchSpec {
            client_class,
            host,
            method,
        } = group_match(name, group)?;
        let (group_scaling, group_processes) = resolve_scaling(
            group.scaling.as_ref(),
            group.processes.map_or(processes, |value| value as u32),
            &format!("worker group {name}: scaling"),
        )?;

        // Section 7.1: the group's own timeouts, checked against the
        // release's once those are resolved below, and its memory policy,
        // resolved over the release's there too.

        let own = group.timeouts.clone().unwrap_or_default();
        let parse = |text: Option<&String>, key: &str| {
            parse_ms(text, key).map_err(|error| format!("worker group {name}: timeouts.{error}"))
        };
        let group_timeouts = crate::model::GroupTimeouts {
            soft_timeout_ms: parse(own.soft_timeout.as_ref(), "soft_timeout")?,
            hard_timeout_ms: parse(own.hard_timeout.as_ref(), "hard_timeout")?,
            hard_drain_grace_ms: parse(own.hard_drain_grace.as_ref(), "hard_drain_grace")?,
            loop_stall_timeout_ms: parse(own.loop_stall_timeout.as_ref(), "loop_stall_timeout")?,
            gil_stall_timeout_ms: parse(own.gil_stall_timeout.as_ref(), "gil_stall_timeout")?,
            start_timeout_ms: parse(own.start_timeout.as_ref(), "start_timeout")?,
        };

        // Section 7.7: the group's own recycling, the release's when it
        // sets none.

        if group.max_requests == Some(0) {
            return Err(format!(
                "worker group {name}: max_requests must be at least 1"
            ));
        }

        let max_lifetime_ms = parse_ms(group.max_lifetime.as_ref(), "max_lifetime")
            .map_err(|error| format!("worker group {name}: {error}"))?;

        if max_lifetime_ms == Some(0) {
            return Err(format!(
                "worker group {name}: max_lifetime must be longer than nothing"
            ));
        }

        let switch_interval_us = group
            .switch_interval
            .as_deref()
            .map(muru_config::parse_switch_interval)
            .transpose()
            .map_err(|error| format!("worker group {name}: switch_interval: {error}"))?;

        // Section 4.6: how long a request waits for one of the group's
        // workers, the one limit on a request that is a group's.

        let served = muru_config::check_request_limits(
            None,
            Some(&muru_config::RequestTimeouts {
                queue_timeout: own.queue_timeout.clone(),
                ..Default::default()
            }),
            None,
        )
        .map_err(|error| format!("worker group {name}: {error}"))?;

        // Section 7.8: the group's own swap settings over the release's,
        // which must leave a way to swap a worker.

        muru_config::check_swap(
            group.max_surge.unwrap_or(max_surge),
            group.max_unavailable.unwrap_or(max_unavailable),
        )
        .map_err(|error| format!("worker group {name}: {error}"))?;

        resolved_groups.push(GroupSpec {
            limits: crate::model::ServedLimits::from_settings(&served),
            name: name.clone(),
            paths: group.paths.clone(),
            mounts: group.mounts.clone(),
            client_class,
            host,
            method,
            optional: group.optional.unwrap_or(false),
            processes: group_processes,
            threads: group.threads.map_or(threads, |value| value as u32),
            sync_threads: group
                .sync_threads
                .map_or(sync_threads, |value| value as u32),
            event_loop: group.event_loop.unwrap_or(event_loop),
            concurrency: group.concurrency.map_or(concurrency, |value| value as u32),
            max_queued_requests: group
                .max_queued_requests
                .map_or(max_queued_requests, |value| value as u64),
            switch_interval_us,
            scaling: group_scaling,
            timeouts: group_timeouts,
            memory: None,
            max_requests: group.max_requests,
            max_lifetime_ms,
            max_surge: group.max_surge,
            max_unavailable: group.max_unavailable,
            initial_processes: initial_count(
                request
                    .group_initial_processes
                    .get(name)
                    .copied()
                    .map(Initial::Own)
                    .or(request.initial_processes.map(Initial::Releases)),
                group_processes,
                &format!("the worker group {name}"),
            )?,
        });
    }

    // Section 6.7: mounts from the declaration, else the source's own
    // table, as checked above.

    let mut resolved_mounts: Vec<MountSpec> = Vec::new();
    let accel_redirect = request
        .accel_redirect
        .or(table.accel_redirect)
        .unwrap_or(false);
    let cgi_local_redirect = request
        .cgi_local_redirect
        .or(table.cgi_local_redirect)
        .unwrap_or(false);

    // Section 4.9: the file hint keys, from the request, else the table.

    let sendfile_roots: Vec<String> = if request.sendfile_roots.is_empty() {
        &table.sendfile_roots
    } else {
        &request.sendfile_roots
    }
    .iter()
    .map(|root| root_by_place(root))
    .collect();
    let sendfile_header = request
        .sendfile_header
        .clone()
        .or_else(|| table.sendfile_header.clone());
    muru_config::check_release_sendfile(&sendfile_roots, sendfile_header.as_deref(), &source)?;

    // Section 6.13: the origins gRPC-Web answers with CORS, likewise.

    let grpc_web_origins = if request.grpc_web_origins.is_empty() {
        table.grpc_web_origins.clone()
    } else {
        request.grpc_web_origins.clone()
    };
    muru_config::check_origins(&grpc_web_origins)?;

    for (name, mount) in mounts {
        let path = mount.path.trim_end_matches('/').to_owned();
        let mount_roots = mount
            .sendfile_roots
            .as_ref()
            .map(|roots| roots.iter().map(|root| root_by_place(root)).collect())
            .unwrap_or_else(|| sendfile_roots.clone());
        let mount_header = mount
            .sendfile_header
            .clone()
            .or_else(|| sendfile_header.clone());
        muru_config::check_release_sendfile(&mount_roots, mount_header.as_deref(), &source)
            .map_err(|error| format!("mount {name}: {error}"))?;

        // Section 4.10: a mount's redirect settings, with the release's
        // as the defaults.

        resolved_mounts.push(MountSpec {
            name: name.clone(),
            path,
            entrypoint: mount.entrypoint.clone(),
            interface: mount.interface.unwrap_or(muru_config::Interface::Auto),
            internal: mount.internal.unwrap_or(false),
            accept_redirects_from: mount.accept_redirects_from.clone(),
            accel_redirect: mount.accel_redirect.unwrap_or(accel_redirect),
            cgi_local_redirect: mount.cgi_local_redirect.unwrap_or(cgi_local_redirect),
            sendfile_roots: mount_roots,
            sendfile_header: mount_header,
            threads: mount.threads,
            concurrency: mount.concurrency.map(|value| value as u32),
            max_connections: mount.max_connections.map(|value| value as u32),
            handoff: mount.handoff,
        });
    }

    // Section 4.9: the release's own directories of files, by path: the
    // table's, then the request's; each directory resolved under the
    // source and checked to exist.

    let static_dirs = resolve_static_dirs(
        static_dirs.unwrap_or(&table.static_dirs),
        &request.static_dirs,
        &source,
    )?;

    // Section 4.6: the release's rules for some of its requests, a
    // declared release's own or else the source's table's, checked as
    // the edge will read them.

    let requests = tables.requests.unwrap_or(&table.requests).to_vec();
    crate::requests::messages(&requests)?;

    // Section 4.23: its rewrite rules, the same way.

    let rewrite = tables.rewrite.unwrap_or(&table.rewrite).to_vec();
    crate::requests::rewrite_messages(&rewrite)?;

    // Section 4.14: the project's own client classes, with their lists
    // read from the source, so that one that cannot be read refuses the
    // release and not a snapshot later.

    let client_classes = table.client_class.clone();
    muru_config::check_client_classes(&client_classes)?;
    crate::clients::ClientPolicies::scoped(
        client_classes
            .iter()
            .map(|class| (class.clone(), source.clone()))
            .collect(),
    )
    .map_err(|error| format!("[[tool.muru.client_class]] {error}"))?;

    // Section 11.2: and its request filters. A name in one that nothing
    // defines refuses nothing.

    let request_filters = table.request_filter.clone();
    muru_config::read_request_filters(&request_filters, muru_common::filters::Level::Project)
        .map_err(|error| format!("[tool.muru] {error}"))?;

    // Section 7.6 and 7.7: the host's own timeouts and recycling, from
    // the request, else the table, else the defaults of appendix C.

    let table_timeouts = table.timeouts.clone().unwrap_or_default();
    let duration_ms =
        |given: Option<u64>, text: Option<&String>, name: &str| -> Result<Option<u64>, String> {
            match (given, text) {
                (Some(ms), _) => Ok(Some(ms)),
                (None, Some(text)) => muru_config::parse_duration(text)
                    .map(|duration| Some(duration.as_millis() as u64))
                    .map_err(|error| format!("{name}: {error}")),
                (None, None) => Ok(None),
            }
        };
    let max_lifetime_ms = duration_ms(
        request.max_lifetime_ms,
        table.max_lifetime.as_ref(),
        "max_lifetime",
    )?;
    let timeouts = crate::model::WorkerTimeouts {
        soft_timeout_ms: duration_ms(
            request.soft_timeout_ms,
            table_timeouts.soft_timeout.as_ref(),
            "soft_timeout",
        )?,
        hard_timeout_ms: duration_ms(
            request.hard_timeout_ms,
            table_timeouts.hard_timeout.as_ref(),
            "hard_timeout",
        )?,
        hard_drain_grace_ms: duration_ms(
            request.hard_drain_grace_ms,
            table_timeouts.hard_drain_grace.as_ref(),
            "hard_drain_grace",
        )?
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().hard_drain_grace_ms),
        shutdown_timeout_ms: duration_ms(
            request.shutdown_timeout_ms,
            table_timeouts.shutdown_timeout.as_ref(),
            "shutdown_timeout",
        )?
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().shutdown_timeout_ms),
        websocket_drain_grace_ms: duration_ms(
            request.websocket_drain_grace_ms,
            table_timeouts.websocket_drain_grace.as_ref(),
            "websocket_drain_grace",
        )?
        .unwrap_or_default(),
        exit_grace_ms: duration_ms(
            request.exit_grace_ms,
            table_timeouts.exit_grace.as_ref(),
            "exit_grace",
        )?
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().exit_grace_ms),
        loop_stall_timeout_ms: duration_ms(
            request.loop_stall_timeout_ms,
            table_timeouts.loop_stall_timeout.as_ref(),
            "loop_stall_timeout",
        )?
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().loop_stall_timeout_ms),
        gil_stall_timeout_ms: duration_ms(
            request.gil_stall_timeout_ms,
            table_timeouts.gil_stall_timeout.as_ref(),
            "gil_stall_timeout",
        )?
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().gil_stall_timeout_ms),
        start_timeout_ms: duration_ms(
            request.start_timeout_ms,
            table_timeouts.start_timeout.as_ref(),
            "start_timeout",
        )?
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().start_timeout_ms),
    };

    if max_lifetime_ms == Some(0) {
        return Err("max_lifetime must be longer than nothing".to_owned());
    }

    // Section 6.4: the GIL switch interval, Python's own when nothing
    // sets one.

    let switch_interval_us = match (request.switch_interval_us, &table.switch_interval) {
        (Some(0), _) => return Err("switch_interval must be longer than nothing".to_owned()),
        (Some(us), _) => Some(us),
        (None, Some(text)) => Some(
            muru_config::parse_switch_interval(text)
                .map_err(|error| format!("switch_interval: {error}"))?,
        ),
        (None, None) => None,
    };

    check_timeouts(&timeouts)?;

    // Section 7.7: the memory policy, the same way.

    let table_memory = table.memory.clone().unwrap_or_default();
    let size =
        |given: Option<u64>, text: Option<&String>, name: &str| -> Result<Option<u64>, String> {
            match (given, text) {
                (Some(bytes), _) => Ok(Some(bytes)),
                (None, Some(text)) => muru_config::parse_size(text)
                    .map(Some)
                    .map_err(|error| format!("memory.{name}: {error}")),
                (None, None) => Ok(None),
            }
        };
    let defaults = crate::model::MemoryPolicy::default();
    let memory = crate::model::MemoryPolicy {
        measure: match request.memory_measure.as_str() {
            "" => table_memory.measure.unwrap_or(defaults.measure),
            given => given
                .parse()
                .map_err(|error: muru_config::ParseError| format!("memory.measure: {error}"))?,
        },
        soft_limit: size(
            request.memory_soft_limit,
            table_memory.soft_limit.as_ref(),
            "soft_limit",
        )?,
        soft_for_ms: duration_ms(
            request.memory_soft_for_ms,
            table_memory.soft_for.as_ref(),
            "memory.soft_for",
        )?
        .unwrap_or(defaults.soft_for_ms),
        reclaim_first: request
            .memory_reclaim_first
            .or(table_memory.reclaim_first)
            .unwrap_or(defaults.reclaim_first),
        hard_limit: size(
            request.memory_hard_limit,
            table_memory.hard_limit.as_ref(),
            "hard_limit",
        )?,
        check_interval_ms: duration_ms(
            request.memory_check_interval_ms,
            table_memory.check_interval.as_ref(),
            "memory.check_interval",
        )?
        .unwrap_or(defaults.check_interval_ms),
    };

    if let (Some(soft), Some(hard)) = (memory.soft_limit, memory.hard_limit)
        && hard < soft
    {
        return Err("memory.hard_limit must not be below memory.soft_limit".to_owned());
    }

    if memory.check_interval_ms == 0 {
        return Err("memory.check_interval must be longer than nothing".to_owned());
    }

    // Section 7.1: each group's timeouts hold the same rules over the
    // release's, and its memory table is resolved over the release's.

    for group in &mut resolved_groups {
        check_timeouts(&group.timeouts.resolve(&timeouts))
            .map_err(|error| format!("worker group {}: {error}", group.name))?;

        if let Some(table) = groups
            .get(&group.name)
            .and_then(|declared| declared.memory.as_ref())
        {
            group.memory = Some(
                memory
                    .with_table(table)
                    .map_err(|error| format!("worker group {}: {error}", group.name))?,
            );
        }
    }

    let (env, env_layers) = resolve_env_specs(
        &table.env,
        "[tool.muru.env]",
        &request.env,
        request_env_layer(tables.declared),
    )?;

    if request.max_requests == Some(0)
        || (request.max_requests.is_none() && table.max_requests == Some(0))
    {
        return Err("max_requests must be at least 1".to_owned());
    }

    // Sections 7.2 and 7.4: the default group's scaling, from the
    // declaration, else the source's own table.

    let (scaling, processes) =
        resolve_scaling(scaling.or(table.scaling.as_ref()), processes, "scaling")?;

    check_idle_host(
        &scaling,
        resolved_groups
            .iter()
            .map(|group| (group.name.as_str(), &group.scaling)),
    )?;

    let (error_pages, error_override, maintenance) = resolve_error_tables(
        tables,
        &table.error_pages,
        table.error_override.as_ref(),
        table.maintenance.as_ref(),
        &source,
    )?;

    let mut layers = resolve_layers(request, &table, tables.declared, &source);
    layers.0.extend(env_layers);

    // Section 11.4: Python logging defaults, the source's table with a
    // declared release's laid over it key by key, each key's layer
    // recorded. The daemon's own defaults go under both when the host
    // starts.

    let source_logging = table
        .logging
        .as_ref()
        .and_then(|logging| logging.python.clone())
        .unwrap_or_default();
    let release_logging = logging
        .and_then(|logging| logging.python.clone())
        .unwrap_or_default();
    let python_logging = source_logging.layered(&release_logging);
    python_logging
        .check()
        .map_err(|error| format!("logging.python {error}"))?;

    for (key, from_release) in logging_keys(&source_logging, &release_logging) {
        let layer = if from_release {
            "the release table"
        } else {
            "[tool.muru]"
        };
        layers.0.insert(key, layer.to_owned());
    }

    // Section 9.12: commands from the declaration, else the source's own
    // table.

    let commands = resolve_commands(tables.commands.unwrap_or(&table.commands))?;
    let services = resolve_services(tables.services.unwrap_or(&table.services))?;

    // Issue 1053: where the command lines were written, which a dry run
    // shows beside them.

    for (key, declared) in [
        ("commands", tables.commands.is_some()),
        ("services", tables.services.is_some()),
    ] {
        let layer = match declared {
            true => "the release table".to_owned(),
            false => format!("[tool.muru.{key}]"),
        };

        layers.0.insert(key.to_owned(), layer);
    }

    // Section 6.15: the instrumentation list is a table, so it comes from
    // the declaration, else the source, never the release before.

    let mut instrumentation = tables
        .instrumentation
        .unwrap_or(&table.instrumentation)
        .to_vec();
    muru_config::check_instrumentation(&instrumentation)?;

    // Section 6.1: preload_modules is a list, so it too comes from the
    // declaration, else the source.

    let preload_modules = tables
        .preload_modules
        .unwrap_or(&table.preload_modules)
        .to_vec();
    muru_config::check_preload_modules(&preload_modules)?;

    // Sections 6.17 and 6.18: lazy_imports and import_report from the
    // declaration, else the source. Their module is not listed by hand;
    // the host is given it at the head of the list when the release
    // starts.

    let lazy_imports = tables.lazy_imports.or(table.lazy_imports) == Some(true);
    let import_report = tables.import_report.or(table.import_report) == Some(true);
    muru_config::lazy_imports_instrumentation(
        Some(lazy_imports),
        Some(import_report),
        0,
        &instrumentation,
    )?;

    // Section 11.6: the source's tracing key puts its module at the head
    // of the list, with the entry points to wrap. A declaration exported
    // from a release already carries the entry, and keeps it as it is.

    let carried = instrumentation
        .iter()
        .any(|entry| entry.module == muru_config::TRACING_MODULE);

    if !carried {
        let entry = muru_config::tracing_instrumentation(
            table.tracing.as_ref(),
            table.tracing_middleware,
            mounts,
            &instrumentation,
        )?;

        if let Some(entry) = entry {
            instrumentation.insert(0, entry);
        }
    }

    let interface = match request.interface.as_str() {
        "" => table.interface.unwrap_or(muru_config::Interface::Auto),
        given => given
            .parse()
            .map_err(|error: muru_config::ParseError| error.to_string())?,
    };

    // Section 6.14: the default mount's handoff, checked against the
    // interface it hands from when that is declared.

    let handoff = match request.handoff.as_str() {
        "" => table.handoff,
        given => Some(
            given
                .parse()
                .map_err(|error: muru_config::ParseError| error.to_string())?,
        ),
    };

    muru_config::check_handoff(handoff, Some(interface))?;

    // Issue 964: the count each group starts with, where the request
    // gives one below the count it is declared with.

    if let Some(unknown) = request
        .group_initial_processes
        .keys()
        .find(|name| !resolved_groups.iter().any(|group| &group.name == *name))
    {
        return Err(format!(
            "initial processes are given for the worker group {unknown}, which the release does not have"
        ));
    }

    let initial_processes = initial_count(
        request.initial_processes.map(Initial::Own),
        processes,
        "the release",
    )?;

    // Issue 1030: the places the project declares travel with the
    // release, each default resolved against its own source at a start.

    muru_config::places::check_declarations(&table.places)?;
    muru_config::vars::check_declarations(&table.vars)?;

    Ok(ReleaseSpec {
        metadata: BTreeMap::new(),
        stored: None,
        secrets: BTreeMap::new(),
        places: table.places.clone(),
        vars: table.vars.clone(),
        limits: crate::model::ServedLimits::from_settings(&served),
        source,
        entrypoint,
        interface,
        python,
        processes,
        initial_processes,
        threads,
        sync_threads,
        event_loop,
        concurrency,
        max_queued_requests,
        preload: match request.preload.as_str() {
            "" => table.preload.unwrap_or(muru_config::Preload::Auto),
            given => given
                .parse()
                .map_err(|error: muru_config::ParseError| error.to_string())?,
        },
        hooks: (!request.hooks.is_empty())
            .then(|| request.hooks.clone())
            .or(table.hooks),
        preload_modules,
        instrumentation,
        lazy_imports,
        import_report,
        factory,
        reflection: request.reflection.or(table.reflection).unwrap_or(false),
        handoff,
        grpc_web_origins,
        groups: resolved_groups,
        mounts: resolved_mounts,
        static_dirs,
        requests,
        rewrite,
        client_classes,
        request_filters,
        accel_redirect,
        cgi_local_redirect,
        sendfile_roots,
        sendfile_header,
        logging: python_logging,
        switch_interval_us,
        max_requests: request.max_requests.or(table.max_requests),
        max_lifetime_ms,
        max_surge,
        max_unavailable,
        timeouts,
        memory,
        env,
        scaling,
        error_pages,
        error_override,
        maintenance,
        http: None,
        layers,
        interpreter,
        build,
        bytecode,
        commands,
        services,
    })
}

/// Section 9.17: a release's services from their tables, checked as a
/// project's are, so that what is fixed with the release can be run.
pub fn resolve_services(
    tables: &BTreeMap<String, muru_config::Service>,
) -> Result<BTreeMap<String, muru_config::Service>, String> {
    for (name, table) in tables {
        if !valid_name(name) {
            return Err(format!("services.{name}: {name:?} is not a valid name"));
        }

        muru_config::check_project_service(table)
            .map_err(|error| format!("services.{name}: {error}"))?;
    }

    Ok(tables.clone())
}

/// Section 9.12: a release's commands from their tables, checked: a
/// valid name, `run` or `call` but not both, a timeout that parses, and
/// inputs with names Python accepts as keywords, patterns that compile,
/// no default where one is required or secret, and every
/// `${input:NAME}` and `input = "NAME"` a declared input, a secret one
/// only as a whole value of `env`, where no command line shows it.
pub fn resolve_commands(
    tables: &BTreeMap<String, muru_config::CommandTable>,
) -> Result<Vec<crate::model::CommandSpec>, String> {
    let mut commands = Vec::with_capacity(tables.len());

    for (name, table) in tables {
        let what = format!("commands.{name}");

        if !valid_name(name) {
            return Err(format!(
                "{what}: a command's name is lowercase letters, digits and hyphens"
            ));
        }

        let call = match (&table.call, table.run.is_empty()) {
            (Some(_), false) => return Err(format!("{what}: give run or call, not both")),
            (None, true) => {
                return Err(format!(
                    "{what}: give run, a program and its arguments, or call, a module:function"
                ));
            }
            (Some(call), true) => {
                let well_formed = call.split_once(':').is_some_and(|(module, function)| {
                    [module, function].iter().all(|part| {
                        !part.is_empty() && part.split('.').all(crate::model::valid_env_name)
                    })
                });

                if !well_formed {
                    return Err(format!(
                        "{what}: call = {call:?} is not module:function, such as shop.ops:backup"
                    ));
                }

                Some(call.clone())
            }
            (None, false) => None,
        };

        let mut inputs = Vec::with_capacity(table.inputs.len());

        for (input, spec) in &table.inputs {
            let what = format!("{what}.inputs.{input}");

            if !crate::model::valid_env_name(input) {
                return Err(format!(
                    "{what}: an input's name is letters, digits and underscores, not starting with a digit"
                ));
            }

            let required = spec.required.unwrap_or(false);
            let secret = spec.secret.unwrap_or(false);

            if spec.default.is_some() && (required || secret) {
                return Err(format!(
                    "{what}: a {} input has no default",
                    if secret { "secret" } else { "required" }
                ));
            }

            if let Some(pattern) = &spec.pattern {
                let anchored = regex::Regex::new(&format!("^(?:{pattern})$"))
                    .map_err(|error| format!("{what}: pattern: {error}"))?;

                if let Some(default) = &spec.default
                    && !anchored.is_match(default)
                {
                    return Err(format!(
                        "{what}: the default {default:?} does not match the pattern"
                    ));
                }
            }

            inputs.push(crate::model::CommandInputSpec {
                name: input.clone(),
                description: spec.description.clone().unwrap_or_default(),
                required,
                default: spec.default.clone(),
                pattern: spec.pattern.clone(),
                secret,
            });
        }

        // Every argument is a template (section 8.7.2, issue 1039), and
        // each input it names is one the command declares. A secret's
        // value goes only into the environment, as a whole value.

        use muru_config::templates::Scope;

        let input = |name: &str| inputs.iter().find(|input| input.name == name);

        let named = |key: &str, template: &muru_config::templates::Template| {
            for (_, name) in template.own() {
                match input(name) {
                    None => {
                        return Err(format!(
                            "{what}: {key}: ${{input:{name}}} names no input of the command"
                        ));
                    }
                    Some(input) if input.secret => {
                        return Err(format!(
                            "{what}: {key}: the secret input {name} is given whole, as an env \
                             value written {{ input = \"{name}\" }}, where no command line and \
                             no other value shows it"
                        ));
                    }
                    Some(_) => {}
                }
            }

            Ok(())
        };

        for template in muru_config::templates::check_arguments(Scope::COMMAND, "run", &table.run)
            .map_err(|error| format!("{what}: {error}"))?
        {
            named("run", &template)?;
        }

        // Its own variables take every form an `env` table does (issue
        // 1034), and an input's value as a form of its own.

        let mut env = Vec::with_capacity(table.env.len());

        for (variable, value) in &table.env {
            if !crate::model::valid_env_name(variable) || variable.starts_with("MURU_") {
                return Err(format!(
                    "{what}: env: {variable} is not a variable name a command can set"
                ));
            }

            let spec = env_spec_from_table(Scope::COMMAND, variable, value)
                .map_err(|error| format!("{what}: {error}"))?;

            match value {
                muru_config::EnvValue::Template(value) => {
                    let template =
                        muru_config::check_env_template(Scope::COMMAND, variable, &value.template)
                            .map_err(|error| format!("{what}: {error}"))?;

                    named(&format!("env.{variable}"), &template)?;
                }
                muru_config::EnvValue::Input(value) if input(&value.input).is_none() => {
                    return Err(format!(
                        "{what}: env.{variable}: input = {:?} names no input of the command",
                        value.input
                    ));
                }
                _ => {}
            }

            env.push(spec);
        }

        muru_config::templates::check(
            Scope::COMMAND,
            &crate::commands::declared_env(&env, &inputs),
        )
        .map_err(|error| format!("{what}: {error}"))?;

        let timeout_ms = table
            .timeout
            .as_deref()
            .map(muru_config::parse_duration)
            .transpose()
            .map_err(|error| format!("{what}: timeout: {error}"))?
            .map(|timeout| timeout.as_millis() as u64);

        // Issue 997: the grace a run has after SIGTERM, whatever stops
        // it. None at all would be a kill at once, so it is refused.

        let stop_timeout_ms = match table.stop_timeout.as_deref() {
            Some(text) => {
                let grace = muru_config::parse_duration(text)
                    .map_err(|error| format!("{what}: stop_timeout: {error}"))?;

                if grace.is_zero() {
                    return Err(format!("{what}: stop_timeout must be longer than nothing"));
                }

                Some(grace.as_millis() as u64)
            }
            None => None,
        };

        let schedule = table
            .schedule
            .as_ref()
            .map(|schedule| resolve_schedule(&what, schedule, &inputs, timeout_ms))
            .transpose()?;

        // Section 9.12 (issue 266): a gate runs with no one to give it
        // inputs, and the release's start or the promotion waits for it,
        // so it needs a timeout and a value for every required input.

        let before_fork = table.before_fork.unwrap_or(false);
        let before_promote = table.before_promote.unwrap_or(false);
        let every_start = table.every_start.unwrap_or(false);

        if every_start && !before_fork {
            return Err(format!("{what}: every_start is for a before_fork gate"));
        }

        if before_fork || before_promote {
            if timeout_ms.is_none() {
                return Err(format!(
                    "{what}: a gate needs a timeout, since the release waits for it"
                ));
            }

            if let Some(input) = inputs.iter().find(|input| input.required) {
                return Err(format!(
                    "{what}: a gate is given no inputs, so the required input {} needs a default \
                     instead",
                    input.name
                ));
            }
        }

        commands.push(crate::model::CommandSpec {
            name: name.clone(),
            description: table.description.clone().unwrap_or_default(),
            run: table.run.clone(),
            call,
            env,
            inputs,
            timeout_ms,
            stop_timeout_ms,
            exclusive: table.exclusive.unwrap_or(false) || before_fork || before_promote,
            schedule,
            before_fork,
            before_promote,
            every_start,
        });
    }

    Ok(commands)
}

/// Section 9.12 (issue 268): a command's schedule, checked. It needs a
/// `cron` or `at_boot`, and the command a `timeout`, so that each run
/// ends and the next uses the release current then. Its cron expression
/// and time zone must read, its inputs be the command's, a secret one
/// only from a secret store, and every required input without a default
/// be given, since no one is there to be asked.
fn resolve_schedule(
    what: &str,
    schedule: &muru_config::CommandSchedule,
    inputs: &[crate::model::CommandInputSpec],
    timeout_ms: Option<u64>,
) -> Result<crate::model::ScheduleSpec, String> {
    let what = format!("{what}.schedule");
    let at_boot = schedule.at_boot.unwrap_or(false);

    if schedule.cron.is_none() && !at_boot {
        return Err(format!("{what}: give cron, at_boot = true, or both"));
    }

    if timeout_ms.is_none() {
        return Err(format!(
            "{what}: a command with a schedule needs a timeout, so that each run ends"
        ));
    }

    if let Some(cron) = &schedule.cron {
        muru_config::cron::Cron::parse(cron).map_err(|error| format!("{what}: cron: {error}"))?;
    }

    muru_config::time_zone(schedule.timezone.as_deref())
        .map_err(|error| format!("{what}: timezone: {error}"))?;

    for (name, value) in &schedule.inputs {
        let Some(input) = inputs.iter().find(|input| input.name == *name) else {
            return Err(format!("{what}.inputs: the command takes no input {name}"));
        };

        if input.secret {
            return Err(format!(
                "{what}.inputs: {name} is secret: give it in secret_inputs as STORE/KEY"
            ));
        }

        if let Some(pattern) = &input.pattern
            && !regex::Regex::new(&format!("^(?:{pattern})$"))
                .is_ok_and(|anchored| anchored.is_match(value))
        {
            return Err(format!(
                "{what}.inputs: {value:?} does not match the pattern of {name}"
            ));
        }
    }

    for (name, reference) in &schedule.secret_inputs {
        if !inputs.iter().any(|input| input.name == *name) {
            return Err(format!(
                "{what}.secret_inputs: the command takes no input {name}"
            ));
        }

        if schedule.inputs.contains_key(name) {
            return Err(format!("{what}: the input {name} is given twice"));
        }

        if !reference
            .split_once('/')
            .is_some_and(|(store, key)| !store.is_empty() && !key.is_empty())
        {
            return Err(format!(
                "{what}.secret_inputs: {name} names {reference:?}, which is not STORE/KEY"
            ));
        }
    }

    if let Some(input) = inputs.iter().find(|input| {
        input.required
            && !schedule.inputs.contains_key(&input.name)
            && !schedule.secret_inputs.contains_key(&input.name)
    }) {
        return Err(format!(
            "{what}: the required input {} has no default, so a scheduled run needs it in \
             inputs or secret_inputs",
            input.name
        ));
    }

    Ok(crate::model::ScheduleSpec {
        cron: schedule.cron.clone(),
        timezone: schedule.timezone.clone(),
        at_boot,
        inputs: schedule.inputs.clone().into_iter().collect(),
        secret_inputs: schedule.secret_inputs.clone().into_iter().collect(),
    })
}

/// Section 9.12: the commands of a release as the tables they came from,
/// for an export.
fn commands_table_from(
    commands: &[crate::model::CommandSpec],
) -> BTreeMap<String, muru_config::CommandTable> {
    commands
        .iter()
        .map(|command| {
            let table = muru_config::CommandTable {
                description: (!command.description.is_empty()).then(|| command.description.clone()),
                run: command.run.clone(),
                call: command.call.clone(),
                env: env_table_from(&command.env),
                inputs: command
                    .inputs
                    .iter()
                    .map(|input| {
                        (
                            input.name.clone(),
                            muru_config::CommandInput {
                                description: (!input.description.is_empty())
                                    .then(|| input.description.clone()),
                                required: input.required.then_some(true),
                                default: input.default.clone(),
                                pattern: input.pattern.clone(),
                                secret: input.secret.then_some(true),
                            },
                        )
                    })
                    .collect(),
                timeout: command
                    .timeout_ms
                    .map(|ms| muru_config::format_duration(Duration::from_millis(ms))),
                stop_timeout: command
                    .stop_timeout_ms
                    .map(|ms| muru_config::format_duration(Duration::from_millis(ms))),
                exclusive: command.exclusive.then_some(true),
                schedule: command
                    .schedule
                    .as_ref()
                    .map(|schedule| muru_config::CommandSchedule {
                        cron: schedule.cron.clone(),
                        timezone: schedule.timezone.clone(),
                        at_boot: schedule.at_boot.then_some(true),
                        inputs: schedule.inputs.iter().cloned().collect(),
                        secret_inputs: schedule.secret_inputs.iter().cloned().collect(),
                    }),
                before_fork: command.before_fork.then_some(true),
                before_promote: command.before_promote.then_some(true),
                every_start: command.every_start.then_some(true),
            };

            (command.name.clone(), table)
        })
        .collect()
}

/// Section 8.2: the build settings for a release, and whether the daemon
/// builds an environment for it.
fn resolve_build(
    request: &pb::DeployRequest,
    table: &muru_config::ToolMuru,
    source: &Path,
    provisioning: &crate::provision::Provisioning,
) -> Result<crate::model::BuildSpec, String> {
    let settings = table.build.clone().unwrap_or_default();

    let when = if request.build_when.is_empty() {
        settings.when.unwrap_or_default()
    } else {
        request
            .build_when
            .parse()
            .map_err(|error: String| format!("--build {error}"))?
    };
    let lock = muru_provision::build::lock_file(source).is_some();
    let venv = source.join(".venv").join("bin").join("python").is_file();

    let builds = match when {
        muru_config::BuildWhen::Never => false,
        muru_config::BuildWhen::Always => lock,
        muru_config::BuildWhen::Auto => lock && !venv,
    };

    if builds && provisioning.active && provisioning.uv.is_none() {
        return Err(format!(
            "{} has a uv.lock and no .venv, so the release needs an environment built, and uv was \
             not found (tools.uv, MURU_UV, beside muructl, PATH); install uv, or deploy a source \
             with its environment built",
            source.display()
        ));
    }

    // The request's extras and groups go beside the table's, each once,
    // so that a declared release which repeats the table's adds nothing.

    let beside = |settings: &[String], request: &[String]| {
        let mut all = settings.to_vec();

        for name in request {
            if !all.contains(name) {
                all.push(name.clone());
            }
        }

        all
    };
    let extras = beside(&settings.extras, &request.build_extras);
    let groups = beside(&settings.groups, &request.build_groups);

    Ok(crate::model::BuildSpec {
        when,
        extras,
        groups,
        source_builds: request
            .build_source_builds
            .or(settings.source_builds)
            .unwrap_or(false),
        compile_bytecode: request
            .build_compile_bytecode
            .or(settings.compile_bytecode)
            .unwrap_or(true),
        builds,
    })
}

/// Section 8.1: the release's interpreter and what the probe found. With
/// provisioning off, the order before probing existed: the request's
/// value as a path, the source's .venv, python3.
fn resolve_interpreter(
    request: &pb::DeployRequest,
    table: &muru_config::ToolMuru,
    source: &Path,
    provisioning: &crate::provision::Provisioning,
    builds: bool,
) -> Result<(PathBuf, Option<crate::model::Interpreter>), String> {
    if !provisioning.active {
        let python = if !request.python.is_empty() {
            PathBuf::from(&request.python)
        } else {
            let venv = source.join(".venv").join("bin").join("python");

            if venv.is_file() {
                venv
            } else {
                PathBuf::from("python3")
            }
        };

        return Ok((python, None));
    }

    let inputs = muru_provision::Inputs {
        mode: muru_provision::Mode::Daemon,
        flag: (!request.python.is_empty()).then_some(request.python.as_str()),
        table: table.python.as_deref(),
        project: source,
        always: builds,
        uv: provisioning.uv.as_ref(),
        isolation: &provisioning.isolation,
    };

    let resolved = installing(provisioning, || muru_provision::resolve(&inputs))?;
    let interpreter = crate::model::Interpreter::from_resolved(&resolved);
    Ok((resolved.python, Some(interpreter)))
}

/// Section 8.1: run `attempt`, a resolution, and when it fails on a
/// request the node cannot satisfy, install the request where downloads
/// are allowed and run it again; otherwise it fails naming the install
/// command.
fn installing<T>(
    provisioning: &crate::provision::Provisioning,
    attempt: impl Fn() -> Result<T, muru_provision::ResolveError>,
) -> Result<T, String> {
    match attempt() {
        Ok(found) => Ok(found),
        Err(muru_provision::ResolveError::NotFound { request, .. })
            if provisioning.downloads_allowed() && provisioning.uv.is_some() =>
        {
            let uv = provisioning.uv.as_ref().expect("uv is present");
            uv.python_install(&request, &provisioning.isolation)
                .map_err(|error| format!("installing Python {request}: {error}"))?;
            attempt().map_err(|error| error.to_string())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Section 3.3: where each of a release's settings comes from, by the
/// keys `release_settings` shows. The build mode and where bytecode goes
/// (section 8.2) come from the request or the source alone, never an
/// earlier release.
fn resolve_layers(
    request: &pb::DeployRequest,
    table: &muru_config::ToolMuru,
    declared: bool,
    source: &Path,
) -> crate::model::Layers {
    let timeouts = table.timeouts.clone().unwrap_or_default();
    let memory = table.memory.clone().unwrap_or_default();
    let venv = source.join(".venv").join("bin").join("python").is_file();

    let python = if request.python.is_empty() && venv {
        "the source's .venv"
    } else if request.python.is_empty()
        && (table.python.is_some() || source.join(".python-version").is_file())
    {
        "the project's Python request"
    } else {
        layer(!request.python.is_empty(), false, declared)
    };

    let keys = [
        (
            "entrypoint",
            layer(
                !request.entrypoint.is_empty(),
                table.entrypoint.is_some(),
                declared,
            ),
        ),
        ("python", python),
        (
            "build.when",
            layer(
                !request.build_when.is_empty(),
                table
                    .build
                    .as_ref()
                    .is_some_and(|build| build.when.is_some()),
                declared,
            ),
        ),
        (
            "bytecode",
            layer(
                !request.bytecode.is_empty(),
                table.bytecode.is_some(),
                declared,
            ),
        ),
        (
            "interface",
            layer(
                !request.interface.is_empty(),
                table.interface.is_some(),
                declared,
            ),
        ),
        (
            "preload",
            layer(
                !request.preload.is_empty(),
                table.preload.is_some(),
                declared,
            ),
        ),
        (
            "processes",
            layer(
                request.processes.is_some(),
                table.processes.is_some(),
                declared,
            ),
        ),
        (
            "threads",
            layer(request.threads.is_some(), table.threads.is_some(), declared),
        ),
        (
            "sync_threads",
            layer(
                request.sync_threads.is_some(),
                table.sync_threads.is_some(),
                declared,
            ),
        ),
        (
            "loop",
            layer(
                !request.r#loop.is_empty(),
                table.event_loop.is_some(),
                declared,
            ),
        ),
        (
            "concurrency",
            layer(
                request.concurrency.is_some(),
                table.concurrency.is_some(),
                declared,
            ),
        ),
        (
            "max_queued_requests",
            layer(false, table.max_queued_requests.is_some(), declared),
        ),
        (
            "max_requests",
            layer(
                request.max_requests.is_some(),
                table.max_requests.is_some(),
                declared,
            ),
        ),
        (
            "switch_interval",
            layer(
                request.switch_interval_us.is_some(),
                table.switch_interval.is_some(),
                declared,
            ),
        ),
        (
            "max_lifetime",
            layer(
                request.max_lifetime_ms.is_some(),
                table.max_lifetime.is_some(),
                declared,
            ),
        ),
        (
            "max_surge",
            layer(
                request.max_surge.is_some(),
                table.max_surge.is_some(),
                declared,
            ),
        ),
        (
            "max_unavailable",
            layer(
                request.max_unavailable.is_some(),
                table.max_unavailable.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.soft_timeout",
            layer(
                request.soft_timeout_ms.is_some(),
                timeouts.soft_timeout.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.hard_timeout",
            layer(
                request.hard_timeout_ms.is_some(),
                timeouts.hard_timeout.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.hard_drain_grace",
            layer(
                request.hard_drain_grace_ms.is_some(),
                timeouts.hard_drain_grace.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.websocket_drain_grace",
            layer(
                request.websocket_drain_grace_ms.is_some(),
                timeouts.websocket_drain_grace.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.exit_grace",
            layer(
                request.exit_grace_ms.is_some(),
                timeouts.exit_grace.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.shutdown_timeout",
            layer(
                request.shutdown_timeout_ms.is_some(),
                timeouts.shutdown_timeout.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.loop_stall_timeout",
            layer(
                request.loop_stall_timeout_ms.is_some(),
                timeouts.loop_stall_timeout.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.gil_stall_timeout",
            layer(
                request.gil_stall_timeout_ms.is_some(),
                timeouts.gil_stall_timeout.is_some(),
                declared,
            ),
        ),
        (
            "timeouts.start_timeout",
            layer(
                request.start_timeout_ms.is_some(),
                timeouts.start_timeout.is_some(),
                declared,
            ),
        ),
        (
            "memory.measure",
            layer(
                !request.memory_measure.is_empty(),
                memory.measure.is_some(),
                declared,
            ),
        ),
        (
            "memory.soft_limit",
            layer(
                request.memory_soft_limit.is_some(),
                memory.soft_limit.is_some(),
                declared,
            ),
        ),
        (
            "memory.soft_for",
            layer(
                request.memory_soft_for_ms.is_some(),
                memory.soft_for.is_some(),
                declared,
            ),
        ),
        (
            "memory.reclaim_first",
            layer(
                request.memory_reclaim_first.is_some(),
                memory.reclaim_first.is_some(),
                declared,
            ),
        ),
        (
            "memory.hard_limit",
            layer(
                request.memory_hard_limit.is_some(),
                memory.hard_limit.is_some(),
                declared,
            ),
        ),
        (
            "memory.check_interval",
            layer(
                request.memory_check_interval_ms.is_some(),
                memory.check_interval.is_some(),
                declared,
            ),
        ),
        (
            "accel_redirect",
            layer(
                request.accel_redirect.is_some(),
                table.accel_redirect.is_some(),
                declared,
            ),
        ),
        (
            "cgi_local_redirect",
            layer(
                request.cgi_local_redirect.is_some(),
                table.cgi_local_redirect.is_some(),
                declared,
            ),
        ),
    ];

    crate::model::Layers(
        keys.into_iter()
            .map(|(key, layer)| (key.to_owned(), layer.to_owned()))
            .collect(),
    )
}

/// How many requests may wait for a worker, as a sentence has it.
fn describe_queued(count: u64) -> String {
    if count == 0 {
        "no limit".to_owned()
    } else {
        count.to_string()
    }
}

/// Section 3.3: a release's settings as `deployment show --effective`
/// shows them beside their layers, by key.
pub fn release_settings(spec: &ReleaseSpec) -> Vec<(&'static str, String)> {
    let optional = |value: Option<u64>, format: fn(u64) -> String| {
        value.map_or_else(|| "off".to_owned(), format)
    };

    vec![
        ("entrypoint", spec.entrypoint.clone()),
        ("python", spec.python.display().to_string()),
        ("build.when", spec.build.when.as_str().to_owned()),
        ("bytecode", spec.bytecode.describe()),
        ("interface", spec.interface.to_string()),
        ("preload", spec.preload.to_string()),
        ("processes", spec.processes.to_string()),
        ("threads", spec.threads.to_string()),
        ("sync_threads", spec.sync_threads.to_string()),
        ("loop", spec.event_loop.to_string()),
        ("concurrency", spec.concurrency.to_string()),
        (
            "max_queued_requests",
            describe_queued(spec.max_queued_requests),
        ),
        (
            "switch_interval",
            describe_switch_interval(spec.switch_interval_us),
        ),
        (
            "max_requests",
            optional(spec.max_requests, |value| value.to_string()),
        ),
        ("max_lifetime", optional(spec.max_lifetime_ms, format_ms)),
        ("max_surge", spec.swap().0.to_string()),
        ("max_unavailable", spec.swap().1.to_string()),
        (
            "timeouts.soft_timeout",
            optional(spec.timeouts.soft_timeout_ms, format_ms),
        ),
        (
            "timeouts.hard_timeout",
            optional(spec.timeouts.hard_timeout_ms, format_ms),
        ),
        (
            "timeouts.hard_drain_grace",
            format_ms(spec.timeouts.hard_drain_grace_ms),
        ),
        (
            "timeouts.shutdown_timeout",
            format_ms(spec.timeouts.shutdown_timeout_ms),
        ),
        (
            "timeouts.websocket_drain_grace",
            format_ms(spec.timeouts.websocket_drain_grace_ms),
        ),
        (
            "timeouts.exit_grace",
            format_ms(spec.timeouts.exit_grace_ms),
        ),
        (
            "timeouts.loop_stall_timeout",
            format_ms(spec.timeouts.loop_stall_timeout_ms),
        ),
        (
            "timeouts.gil_stall_timeout",
            format_ms(spec.timeouts.gil_stall_timeout_ms),
        ),
        (
            "timeouts.start_timeout",
            format_ms(spec.timeouts.start_timeout_ms),
        ),
        ("memory.measure", spec.memory.measure.to_string()),
        (
            "memory.soft_limit",
            optional(spec.memory.soft_limit, muru_config::format_size),
        ),
        ("memory.soft_for", format_ms(spec.memory.soft_for_ms)),
        (
            "memory.reclaim_first",
            spec.memory.reclaim_first.to_string(),
        ),
        (
            "memory.hard_limit",
            optional(spec.memory.hard_limit, muru_config::format_size),
        ),
        (
            "memory.check_interval",
            format_ms(spec.memory.check_interval_ms),
        ),
        ("accel_redirect", spec.accel_redirect.to_string()),
        ("cgi_local_redirect", spec.cgi_local_redirect.to_string()),
    ]
}

/// Section 3.3: each setting of the releases an exported document
/// declares, with the layer it came from, one line a setting, for
/// `deployment show --effective`.
pub fn release_layers(store: &Store, document: &Document) -> Result<Vec<String>, StoreError> {
    let mut lines = Vec::new();

    for (app, table) in &document.app {
        for id in table.release.keys() {
            let release = store.release(app, id)?;

            if release.spec.http.is_some() {
                continue;
            }

            if release.spec.layers.is_empty() {
                lines.push(format!(
                    "{app}@{id}: made before Muru recorded where settings come from"
                ));
                continue;
            }

            for (key, value) in release_settings(&release.spec) {
                let layer = release
                    .spec
                    .layers
                    .0
                    .get(key)
                    .map_or("not recorded", String::as_str);
                lines.push(format!("{app}@{id}: {key} = {value} ({layer})"));
            }
        }
    }

    Ok(lines)
}

/// A level's own limits on a request by the key a table gives each, with
/// its value as the table writes it, those set alone.
pub(crate) fn served_settings(limits: &crate::model::ServedLimits) -> Vec<(String, String)> {
    limits
        .max_body_size_text()
        .map(|size| ("max_body_size".to_owned(), size))
        .into_iter()
        .chain(
            limits
                .websocket_size_text()
                .map(|size| ("websocket_max_message_size".to_owned(), size)),
        )
        .chain(
            limits
                .timeouts()
                .into_iter()
                .map(|(key, value)| (format!("timeouts.{key}"), value)),
        )
        .collect()
}

/// Section 4.6: the limits on a request that the releases an exported
/// document declares set, with those of their rules and the
/// queue_timeout of their worker groups, one line a limit, for
/// `deployment show --effective`, and after them each of those that a
/// cap lowers, with the cap.
pub fn served_layers(
    store: &Store,
    document: &Document,
    node: &muru_edge::Limits,
) -> Result<Vec<String>, StoreError> {
    let mut lines = Vec::new();

    for (app, table) in &document.app {
        for id in table.release.keys() {
            let spec = store.release(app, id)?.spec;

            for (key, value) in served_settings(&spec.limits) {
                lines.push(format!("{app}@{id}: {key} = {value} (the release)"));
            }

            for group in &spec.groups {
                for (key, value) in served_settings(&group.limits) {
                    lines.push(format!(
                        "{app}@{id} group {}: {key} = {value} (the worker group)",
                        group.name
                    ));
                }
            }

            for (rule, limits) in crate::requests::limits_of(&spec.requests) {
                for (key, value) in served_settings(&limits) {
                    lines.push(format!(
                        "{app}@{id} requests {rule}: {key} = {value} (the requests rule)"
                    ));
                }
            }

            for line in crate::caps::lowered_for(store, app, &spec, node) {
                lines.push(format!("{app}@{id}: {line}"));
            }
        }
    }

    Ok(lines)
}

/// A `timeouts` table with a level's request timeouts put in (section
/// 4.6), the table made when the level sets any and there was none.
fn with_served(
    table: Option<muru_config::Timeouts>,
    limits: &crate::model::ServedLimits,
) -> Option<muru_config::Timeouts> {
    if limits.timeouts().is_empty() {
        return table;
    }

    let mut table = table.unwrap_or_default();
    limits.fill(&mut table);
    Some(table)
}

/// Section 4.6: the limits of each route an exported document declares,
/// one line a limit, for `deployment show --effective`: the value in
/// force for a request that the application's rules do not cover, with
/// where it came from (the serving release of the application the route
/// goes to, the route itself where no application is behind it, or the
/// default) and the cap that lowered it, when one did: the route's, the
/// application's or the virtual host's `limits`, or the daemon's
/// `[limits]`. A rule or a worker group of the release may ask its own
/// for the requests it covers, which `served_layers` lists.
pub fn route_layers(store: &Store, document: &Document, node: &muru_edge::Limits) -> Vec<String> {
    use crate::caps;

    let stored: BTreeMap<String, VirtualHost> =
        store.hosts().unwrap_or_default().into_iter().collect();
    let table = caps::table;
    let mut lines = Vec::new();

    for route in &document.route {
        let own = table(route.limits.as_ref());
        let host = table(
            document
                .host
                .get(&route.host)
                .or_else(|| stored.get(&route.host))
                .and_then(|host| host.limits.as_ref()),
        );

        // The release that serves the route's application, when it has
        // one and nothing else chooses among its releases.

        let app = (!route.app.is_empty())
            .then(|| store.app(&route.app).ok())
            .flatten();
        let serving = app
            .as_ref()
            .and_then(|app| app.current.clone())
            .and_then(|id| Some((store.release(&route.app, &id).ok()?.spec.limits, id)));

        // An application asks and the route caps it; nothing behind an
        // upstream or a directory can ask, so the route's are the values.

        let (asked, from, specific) = if route.app.is_empty() {
            (
                own,
                "the route".to_owned(),
                vec![caps::Level {
                    name: format!("host {}'s limits", route.host),
                    caps: host,
                }],
            )
        } else {
            (
                serving
                    .as_ref()
                    .map_or([None; caps::COUNT], |(limits, _)| caps::stated(limits)),
                serving
                    .as_ref()
                    .map(|(_, id)| format!("release {}@{id}", route.app))
                    .unwrap_or_default(),
                vec![
                    caps::Level {
                        name: "the route's limits".to_owned(),
                        caps: own,
                    },
                    caps::Level {
                        name: format!("application {}'s limits", route.app),
                        caps: app
                            .map_or([None; caps::COUNT], |app| caps::stated(&app.settings.cap())),
                    },
                    caps::Level {
                        name: format!("host {}'s limits", route.host),
                        caps: host,
                    },
                ],
            )
        };

        let context = caps::Context {
            specific,
            ..caps::Context::node(&node.caps, caps::NODE)
        };

        for (index, key) in caps::KEYS.iter().enumerate() {
            let settled = context.settle(index, asked[index]);

            let from = match (asked[index], &settled.lowered) {
                (Some(_), None) => from.clone(),
                (None, None) => "default".to_owned(),
                (Some(asked), Some((_, cap))) => format!(
                    "{from} asks {}; lowered to the cap of {cap}",
                    caps::text(index, asked)
                ),
                (None, Some((before, cap))) => format!(
                    "default {}; lowered to the cap of {cap}",
                    caps::text(index, *before)
                ),
            };

            lines.push(format!(
                "route {} {}: {key} = {} ({from})",
                route.host,
                route.key(),
                caps::text(index, settled.value),
            ));
        }
    }

    lines
}

/// Section 4.9: the release's own directories of files, layered by
/// path prefix: the table's, then the request's, each directory taken
/// under the source when relative and checked to be one. Nothing comes
/// from an earlier release (issue 861), whose directory may be in
/// another source.
fn resolve_static_dirs(
    table: &[muru_config::StaticDir],
    request: &[pb::StaticDir],
    source: &Path,
) -> Result<Vec<StaticSpec>, String> {
    muru_config::check_release_static(table, source)?;
    let mut by_path: BTreeMap<String, StaticSpec> = BTreeMap::new();

    for entry in table {
        by_path.insert(prefix_key(&entry.path), static_spec(entry, source)?);
    }

    for entry in request {
        let table_entry = muru_config::StaticDir {
            path: entry.path.clone(),
            dir: entry.dir.clone(),
            ..Default::default()
        };
        muru_config::check_release_static(std::slice::from_ref(&table_entry), source)?;
        by_path.insert(prefix_key(&entry.path), static_spec(&table_entry, source)?);
    }

    Ok(by_path.into_values().collect())
}

/// A directory in the source as a release records it: relative, with
/// `.` left out, so `./assets`, `assets/` and `source:assets` are one.
/// What reaches here was read by `Place::parse`, which refuses a path
/// that leaves the source or is absolute (issue 1027), so there is no
/// other component to leave out.
fn in_source(within: &str) -> PathBuf {
    use std::path::Component;

    debug_assert!(
        Path::new(within)
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir)),
        "{within:?} is not a directory in the source"
    );

    Path::new(within)
        .components()
        .filter(|component| matches!(component, Component::Normal(_)))
        .collect()
}

/// A file hint root as a release records it (issue 900): one in the
/// source, `source:SUBDIR` or a relative path, by its place, so an
/// export names it as `source:SUBDIR`; any other as it is written.
fn root_by_place(root: &str) -> String {
    match muru_config::places::Place::parse(root)
        .ok()
        .and_then(|place| place.in_source())
    {
        Some(within) => format!("source:{}", in_source(within).display()),
        None => root.to_owned(),
    }
}

/// A prefix as paths are matched by it, without a trailing slash.
fn prefix_key(path: &str) -> String {
    muru_edge::routing::group_prefix(path)
}

/// One of the release's own directories, resolved and checked. One in a
/// place Muru provides (issues 849 and 850), `media:` or `static:`, is
/// kept by its place, since that is resolved when the release runs, and
/// is not checked: the application fills it. One in the source, written
/// `source:SUBDIR` or as a relative path (issue 900), is kept by its
/// place too, so the release's own source is what it names, and is
/// checked to be a directory there. One in a named place (issue 1030) is
/// kept by the place's name and resolved when the release runs, as its
/// binding may change; an absolute path is refused by the parse.
fn static_spec(entry: &muru_config::StaticDir, source: &Path) -> Result<StaticSpec, String> {
    let place = muru_config::places::Place::parse_in(&entry.dir, Some(source))
        .map_err(|error| format!("static {}: {error}", entry.path))?;

    let (dir, within) = match (place, place.in_source()) {
        (muru_config::places::Place::Media(rest), _) => {
            (PathBuf::from(rest), Some(crate::model::Within::Media))
        }
        (muru_config::places::Place::Static(rest), _) => {
            (PathBuf::from(rest), Some(crate::model::Within::Static))
        }
        (muru_config::places::Place::Named(place, rest), _) => (
            PathBuf::from(rest),
            Some(crate::model::Within::Place(place.to_owned())),
        ),
        (_, Some(within)) => {
            let dir = in_source(within);

            if !source.join(&dir).is_dir() {
                return Err(format!(
                    "static {}: {} is not a directory",
                    entry.path,
                    source.join(&dir).display()
                ));
            }

            (dir, Some(crate::model::Within::Source))
        }
        (_, None) => {
            // What is left is data: or uploads:, which the parse refused.

            return Err(format!(
                "static {}: {:?} names no directory to serve",
                entry.path, entry.dir
            ));
        }
    };

    let cache = entry.cache.as_ref();
    Ok(StaticSpec {
        path: entry.path.clone(),
        dir,
        index: entry.index.clone(),
        fallback_file: entry.fallback.clone(),
        cache_max_age_s: cache
            .and_then(|cache| cache.max_age.as_deref())
            .map(|text| {
                muru_config::parse_duration(text)
                    .map(|duration| duration.as_secs())
                    .map_err(|error| format!("static {}: cache.max_age: {error}", entry.path))
            })
            .transpose()?,
        cache_immutable: cache.and_then(|cache| cache.immutable).unwrap_or(false),
        cache_except: cache.map(|cache| cache.except.clone()).unwrap_or_default(),
        redirect_slash: entry.redirect_slash.unwrap_or(true),
        case_insensitive: entry.case.as_deref() == Some("insensitive"),
        within,
    })
}

/// Section 10.8: the environment, the table's entries with the
/// request's over them, references kept as references.
/// The release's variables, by name: its table's, then the request's,
/// each with the layer it came from under `env.NAME` (section 3.3). A
/// template that refers to its own variable keeps the entry it is laid
/// over (section 8.7.1), and the templates are checked together: none
/// refers to a secret, and none is in a cycle.
fn resolve_env_specs(
    table: &BTreeMap<String, muru_config::EnvValue>,
    table_layer: &str,
    request: &[pb::EnvEntry],
    request_layer: &str,
) -> Result<(Vec<EnvSpec>, BTreeMap<String, String>), String> {
    let mut env_table: BTreeMap<String, EnvSpec> = BTreeMap::new();
    let mut layers: BTreeMap<String, String> = BTreeMap::new();

    for (name, value) in table {
        env_table.insert(
            name.clone(),
            env_spec_from_table(muru_config::templates::Scope::ENV, name, value)?,
        );
        layers.insert(env_layer(name), table_layer.to_owned());
    }

    for entry in request {
        let lower = env_table.remove(&entry.name);
        env_table.insert(entry.name.clone(), EnvSpec::from_entry(entry)?.over(lower));
        layers.insert(env_layer(&entry.name), request_layer.to_owned());
    }

    let env: Vec<EnvSpec> = env_table.into_values().collect();
    muru_config::templates::check(
        muru_config::templates::Scope::ENV,
        &EnvSpec::declared_env(&env),
    )?;

    Ok((env, layers))
}

/// The layer of a variable the request gives (issue 1035): a declared
/// release's own table, else a deploy's `--env`.
fn request_env_layer(declared: bool) -> &'static str {
    if declared {
        "the release table"
    } else {
        "--env"
    }
}

/// The key a variable's layer is recorded under (section 3.3).
pub fn env_layer(name: &str) -> String {
    format!("env.{name}")
}

/// Section 4.12: the release's error pages, override and maintenance
/// exemptions, from the declared tables else the fallbacks (the
/// source's own [tool.muru] table); a page file is checked to exist
/// under the source.
type ErrorTables = (
    BTreeMap<String, muru_config::ErrorPage>,
    Option<muru_config::ErrorOverride>,
    Option<muru_config::Maintenance>,
);

fn resolve_error_tables(
    tables: &Tables<'_>,
    fallback_pages: &BTreeMap<String, muru_config::ErrorPage>,
    fallback_override: Option<&muru_config::ErrorOverride>,
    fallback_maintenance: Option<&muru_config::Maintenance>,
    source: &Path,
) -> Result<ErrorTables, String> {
    let error_pages = tables
        .error_pages
        .cloned()
        .unwrap_or_else(|| fallback_pages.clone());
    muru_config::check_error_pages(&error_pages, true)?;

    for (key, page) in &error_pages {
        if let Some(file) = &page.file
            && !source.join(file).is_file()
        {
            return Err(format!(
                "error_pages: {key}: {} is not a file",
                source.join(file).display()
            ));
        }
    }

    let error_override = tables
        .error_override
        .cloned()
        .or_else(|| fallback_override.cloned());

    if let Some(override_) = &error_override {
        muru_config::check_error_override(override_)?;
    }

    let maintenance = tables
        .maintenance
        .cloned()
        .or_else(|| fallback_maintenance.cloned());

    if let Some(maintenance) = &maintenance {
        muru_config::check_maintenance(maintenance)?;
    }

    Ok((error_pages, error_override, maintenance))
}

/// A request's restart settings as the `restart` table they amount to.
pub(crate) fn restart_table_from(
    settings: &pb::RestartSettings,
) -> Result<muru_config::Restart, String> {
    let codes = settings
        .success_exit_codes
        .iter()
        .map(|code| {
            u8::try_from(*code).map_err(|_| {
                format!("restart.success_exit_codes: {code} is not an exit status, 0 to 255")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(muru_config::Restart {
        policy: parse_optional(&settings.policy)?,
        success_exit_codes: (!codes.is_empty()).then_some(codes),
        delay: settings.delay_ms.map(format_ms),
        max_delay: settings.max_delay_ms.map(format_ms),
        stable_after: settings.stable_after_ms.map(format_ms),
        give_up_after: settings.give_up_after,
    })
}

/// A `restart` table as a request's restart settings; a wait that does
/// not parse is left out, and the validation of the declared release
/// reports it.
fn restart_settings_from(table: &muru_config::Restart) -> pb::RestartSettings {
    pb::RestartSettings {
        policy: table
            .policy
            .map(|policy| policy.as_str().to_owned())
            .unwrap_or_default(),
        success_exit_codes: table
            .success_exit_codes
            .iter()
            .flatten()
            .map(|code| u32::from(*code))
            .collect(),
        delay_ms: duration_field(table.delay.as_ref()),
        max_delay_ms: duration_field(table.max_delay.as_ref()),
        stable_after_ms: duration_field(table.stable_after.as_ref()),
        give_up_after: table.give_up_after,
    }
}

/// A `restart` table, already checked, with the defaults filled in.
pub(crate) fn restart_spec_from(table: Option<&muru_config::Restart>) -> crate::model::RestartSpec {
    let defaults = crate::model::RestartSpec::default();

    let Some(table) = table else {
        return defaults;
    };

    let wait =
        |text: &Option<String>, default: u64| duration_field(text.as_ref()).unwrap_or(default);

    crate::model::RestartSpec {
        policy: table.policy.unwrap_or(defaults.policy),
        success_exit_codes: table
            .success_exit_codes
            .clone()
            .unwrap_or(defaults.success_exit_codes),
        delay_ms: wait(&table.delay, defaults.delay_ms),
        max_delay_ms: wait(&table.max_delay, defaults.max_delay_ms),
        stable_after_ms: wait(&table.stable_after, defaults.stable_after_ms),
        give_up_after: table.give_up_after,
    }
}

/// A request's liveness settings as the `liveness` table they amount to.
fn liveness_table_from(settings: &pb::LivenessSettings) -> muru_config::Liveness {
    muru_config::Liveness {
        path: settings.path.clone(),
        interval: settings.interval_ms.map(format_ms),
        timeout: settings.timeout_ms.map(format_ms),
        failures: settings.failures,
    }
}

/// A `liveness` table as a request's liveness settings; a wait that does
/// not parse is left out, and the validation of the declared release
/// reports it.
fn liveness_settings_from(table: &muru_config::Liveness) -> pb::LivenessSettings {
    pb::LivenessSettings {
        path: table.path.clone(),
        interval_ms: duration_field(table.interval.as_ref()),
        timeout_ms: duration_field(table.timeout.as_ref()),
        failures: table.failures,
    }
}

/// A `liveness` table, already checked, with the defaults filled in:
/// without a path of its own it asks for the readiness path.
fn liveness_spec_from(
    table: &muru_config::Liveness,
    readiness_path: Option<&str>,
) -> crate::model::LivenessSpec {
    let wait = |text: &Option<String>, default: Duration| {
        duration_field(text.as_ref()).unwrap_or(default.as_millis() as u64)
    };

    crate::model::LivenessSpec {
        path: table
            .path
            .clone()
            .or_else(|| readiness_path.map(str::to_owned)),
        interval_ms: wait(&table.interval, muru_config::DEFAULT_LIVENESS_INTERVAL),
        timeout_ms: wait(&table.timeout, muru_config::DEFAULT_LIVENESS_TIMEOUT),
        failures: table
            .failures
            .unwrap_or(muru_config::DEFAULT_LIVENESS_FAILURES)
            .max(1),
    }
}

/// A resolved liveness check as the table that declares it, every key
/// written.
fn liveness_table_of(spec: &crate::model::LivenessSpec) -> muru_config::Liveness {
    muru_config::Liveness {
        path: spec.path.clone(),
        interval: Some(format_ms(spec.interval_ms)),
        timeout: Some(format_ms(spec.timeout_ms)),
        failures: Some(spec.failures),
    }
}

/// A resolved restart policy as the table that declares it, every key
/// written.
fn restart_table_of(spec: &crate::model::RestartSpec) -> muru_config::Restart {
    muru_config::Restart {
        policy: Some(spec.policy),
        success_exit_codes: Some(spec.success_exit_codes.clone()),
        delay: Some(format_ms(spec.delay_ms)),
        max_delay: Some(format_ms(spec.max_delay_ms)),
        stable_after: Some(format_ms(spec.stable_after_ms)),
        give_up_after: spec.give_up_after,
    }
}

/// A deploy request's keys as the release table they amount to, for the
/// kind check of section 9.9: which keys are set is what matters.
pub(crate) fn kind_table_from(request: &pb::DeployRequest) -> Result<muru_config::Release, String> {
    let readiness = (!request.readiness_path.is_empty() || request.readiness_timeout_ms.is_some())
        .then(|| muru_config::Readiness {
            path: (!request.readiness_path.is_empty()).then(|| request.readiness_path.clone()),
            timeout: request.readiness_timeout_ms.map(format_ms),
        });
    let restart = request
        .restart
        .as_ref()
        .map(restart_table_from)
        .transpose()?;
    let liveness = request.liveness.as_ref().map(liveness_table_from);
    let timeouts_given = request.soft_timeout_ms.is_some()
        || request.hard_timeout_ms.is_some()
        || request.hard_drain_grace_ms.is_some()
        || request.shutdown_timeout_ms.is_some()
        || request.websocket_drain_grace_ms.is_some()
        || request.exit_grace_ms.is_some()
        || request.loop_stall_timeout_ms.is_some()
        || request.gil_stall_timeout_ms.is_some()
        || request.start_timeout_ms.is_some();
    let memory_given = !request.memory_measure.is_empty()
        || request.memory_soft_limit.is_some()
        || request.memory_soft_for_ms.is_some()
        || request.memory_reclaim_first.is_some()
        || request.memory_hard_limit.is_some()
        || request.memory_check_interval_ms.is_some();

    Ok(muru_config::Release {
        metadata: BTreeMap::new(),
        static_dirs: request
            .static_dirs
            .iter()
            .map(|entry| muru_config::StaticDir {
                path: entry.path.clone(),
                dir: entry.dir.clone(),
                ..Default::default()
            })
            .collect(),
        requests: Vec::new(),
        rewrite: Vec::new(),
        kind: parse_optional(&request.kind)?,
        profile: parse_optional(&request.profile)?,
        command: request.command.clone(),
        cwd: None,
        bind: parse_optional(&request.bind)?,
        instances: request.instances,
        readiness,
        restart,
        liveness,
        stop_signal: (!request.stop_signal.is_empty()).then(|| request.stop_signal.clone()),
        source: Some(request.source.clone().into()),
        entrypoint: request.entrypoint.clone(),
        interface: parse_optional(&request.interface)?,
        reflection: request.reflection,
        handoff: None,
        grpc_web_origins: request.grpc_web_origins.clone(),
        factory: request.factory,
        factory_phase: parse_optional(&request.factory_phase)?,
        python: (!request.python.is_empty()).then(|| request.python.clone()),
        build: None,
        bytecode: None,
        processes: request.processes.map(|value| value as usize),
        threads: request.threads.map(|value| value as usize),
        sync_threads: request.sync_threads.map(|value| value as usize),
        event_loop: parse_optional(&request.r#loop)?,
        concurrency: request.concurrency.map(|value| value as usize),
        scaling: None,
        preload: parse_optional(&request.preload)?,
        hooks: (!request.hooks.is_empty()).then(|| request.hooks.clone()),
        preload_modules: None,
        instrumentation: None,
        lazy_imports: None,
        import_report: None,
        groups: BTreeMap::new(),
        mounts: BTreeMap::new(),
        logging: None,
        switch_interval: request
            .switch_interval_us
            .map(muru_config::format_switch_interval),
        max_requests: request.max_requests,
        max_lifetime: request.max_lifetime_ms.map(format_ms),
        max_surge: request.max_surge,
        max_unavailable: request.max_unavailable,
        timeouts: timeouts_given.then(|| muru_config::Timeouts {
            soft_timeout: request.soft_timeout_ms.map(format_ms),
            hard_timeout: request.hard_timeout_ms.map(format_ms),
            hard_drain_grace: request.hard_drain_grace_ms.map(format_ms),
            shutdown_timeout: request.shutdown_timeout_ms.map(format_ms),
            websocket_drain_grace: request.websocket_drain_grace_ms.map(format_ms),
            exit_grace: request.exit_grace_ms.map(format_ms),
            loop_stall_timeout: request.loop_stall_timeout_ms.map(format_ms),
            gil_stall_timeout: request.gil_stall_timeout_ms.map(format_ms),
            start_timeout: request.start_timeout_ms.map(format_ms),
            ..muru_config::Timeouts::default()
        }),
        max_body_size: None,
        max_queued_requests: None,
        websocket_max_message_size: None,
        memory: match memory_given {
            true => Some(muru_config::Memory {
                measure: parse_optional(&request.memory_measure)
                    .map_err(|error| format!("memory.measure: {error}"))?,
                soft_limit: request.memory_soft_limit.map(|bytes| bytes.to_string()),
                soft_for: request.memory_soft_for_ms.map(format_ms),
                reclaim_first: request.memory_reclaim_first,
                hard_limit: request.memory_hard_limit.map(|bytes| bytes.to_string()),
                check_interval: request.memory_check_interval_ms.map(format_ms),
            }),
            false => None,
        },
        env: BTreeMap::new(),
        accel_redirect: request.accel_redirect,
        cgi_local_redirect: request.cgi_local_redirect,
        sendfile_roots: request.sendfile_roots.clone(),
        sendfile_header: request.sendfile_header.clone(),
        error_pages: BTreeMap::new(),
        error_override: None,
        maintenance: None,
        commands: BTreeMap::new(),
        services: BTreeMap::new(),
    })
}

/// A setting as a request writes it: none when empty, else parsed.
fn parse_optional<T: std::str::FromStr<Err = muru_config::ParseError>>(
    text: &str,
) -> Result<Option<T>, String> {
    if text.is_empty() {
        return Ok(None);
    }

    text.parse()
        .map(Some)
        .map_err(|error: muru_config::ParseError| error.to_string())
}

/// Milliseconds as a duration a table writes.
pub(crate) fn format_ms(ms: u64) -> String {
    muru_config::format_duration(Duration::from_millis(ms))
}

/// Section 9.9: a managed HTTP release's spec from a request already
/// checked against its kind: the command, the server, how it binds and
/// is probed, its environment built or found, the environment variables
/// and the error tables, with the worker settings left at their
/// defaults, unused.
fn resolve_http_spec(
    request: &pb::DeployRequest,
    table: &muru_config::Release,
    source: PathBuf,
    tables: &Tables<'_>,
    provisioning: &crate::provision::Provisioning,
) -> Result<ReleaseSpec, String> {
    let readiness_timeout_ms = request
        .readiness_timeout_ms
        .unwrap_or(crate::servers::READINESS_TIMEOUT.as_millis() as u64);

    if readiness_timeout_ms == 0 {
        return Err("readiness.timeout must be longer than nothing".to_owned());
    }

    let shutdown_timeout_ms = request
        .shutdown_timeout_ms
        .unwrap_or_else(|| crate::model::WorkerTimeouts::default().shutdown_timeout_ms);

    if shutdown_timeout_ms == 0 {
        return Err("shutdown_timeout must be longer than nothing".to_owned());
    }

    // Issue 964: a managed server's instances are not scaled, so there
    // is no count for one to grow to from a smaller start.

    if request.initial_processes.is_some() || !request.group_initial_processes.is_empty() {
        return Err(
            "initial processes are for a release of workers; a managed HTTP server's instances are not scaled"
                .to_owned(),
        );
    }

    // Issue 1014: the limits each instance's process group is held to,
    // the kind check having refused the worker's other memory keys.

    let memory = crate::model::MemoryPolicy {
        soft_limit: request.memory_soft_limit,
        soft_for_ms: request
            .memory_soft_for_ms
            .unwrap_or(crate::model::MemoryPolicy::default().soft_for_ms),
        hard_limit: request.memory_hard_limit,
        ..crate::model::MemoryPolicy::default()
    };

    let (env, env_layers) = resolve_env_specs(
        &BTreeMap::new(),
        "",
        &request.env,
        request_env_layer(tables.declared),
    )?;
    let (error_pages, error_override, maintenance) =
        resolve_error_tables(tables, &BTreeMap::new(), None, None, &source)?;
    muru_config::check_release_sendfile(
        &table.sendfile_roots,
        table.sendfile_header.as_deref(),
        &source,
    )?;

    // Section 4.6: a managed server's rules for some of its requests
    // are its declared table's, since it reads no project table.

    let requests = tables.requests.unwrap_or_default().to_vec();
    crate::requests::messages(&requests)?;

    // Section 4.23: its rewrite rules, the same way.

    let rewrite = tables.rewrite.unwrap_or_default().to_vec();
    crate::requests::rewrite_messages(&rewrite)?;

    // Issue 1215: the server runs on an environment as a release of
    // workers does, chosen from the build table and the source alone.

    let (python, build) = server_interpreter(request, &source, provisioning)?;

    // A managed server's release reads no project table, so it declares
    // no places: those it names are bound by its application's table or
    // are the daemon's machine-wide ones (issue 1030).

    Ok(ReleaseSpec {
        metadata: BTreeMap::new(),
        stored: None,
        requests,
        rewrite,
        client_classes: Vec::new(),
        request_filters: Vec::new(),
        secrets: BTreeMap::new(),
        places: BTreeMap::new(),
        vars: BTreeMap::new(),
        limits: tables
            .limits
            .map(|declared| crate::model::ServedLimits::from_settings(&declared))
            .unwrap_or_default(),
        source,
        entrypoint: String::new(),
        interface: muru_config::Interface::Auto,
        python,
        processes: 0,
        initial_processes: None,
        threads: 0,
        sync_threads: 0,
        event_loop: muru_config::EventLoop::default(),
        concurrency: 0,
        max_queued_requests: 0,
        preload: muru_config::Preload::Auto,
        hooks: None,
        preload_modules: Vec::new(),
        instrumentation: Vec::new(),
        lazy_imports: false,
        import_report: false,
        factory: None,
        reflection: false,
        handoff: None,
        grpc_web_origins: Vec::new(),
        groups: Vec::new(),
        mounts: Vec::new(),
        static_dirs: Vec::new(),
        accel_redirect: false,
        cgi_local_redirect: false,
        sendfile_roots: table
            .sendfile_roots
            .iter()
            .map(|root| root_by_place(root))
            .collect(),
        sendfile_header: table.sendfile_header.clone(),
        logging: muru_config::PythonLogging::default(),
        switch_interval_us: None,
        max_requests: None,
        max_lifetime_ms: None,
        max_surge: muru_config::DEFAULT_MAX_SURGE,
        max_unavailable: muru_config::DEFAULT_MAX_UNAVAILABLE,
        timeouts: crate::model::WorkerTimeouts {
            shutdown_timeout_ms,
            exit_grace_ms: 0,
            ..crate::model::WorkerTimeouts::default()
        },
        memory,
        env,
        scaling: ScalingSpec::default(),
        error_pages,
        error_override,
        maintenance,
        http: Some(HttpServerSpec {
            profile: table.profile.unwrap_or(muru_config::ServerProfile::Generic),
            command: request.command.clone(),
            bind: table.bind.unwrap_or(muru_config::ServerBind::Unix),
            instances: request.instances.unwrap_or(1).max(1),
            readiness_path: (!request.readiness_path.is_empty())
                .then(|| request.readiness_path.clone()),
            readiness_timeout_ms,
            stop_signal: table.stop_signal.clone(),
            restart: restart_spec_from(table.restart.as_ref()),
            liveness: table.liveness.as_ref().map(|liveness| {
                liveness_spec_from(
                    liveness,
                    (!request.readiness_path.is_empty()).then_some(request.readiness_path.as_str()),
                )
            }),
        }),
        layers: crate::model::Layers({
            // Issue 1053: where the command was written.

            let mut layers = env_layers;
            layers.insert(
                "command".to_owned(),
                match tables.declared {
                    true => "the release table",
                    false => "deploy flags",
                }
                .to_owned(),
            );
            layers
        }),
        interpreter: None,
        build,
        bytecode: crate::model::BytecodeSpec::default(),
        commands: Vec::new(),
        services: resolve_services(tables.services.unwrap_or(&BTreeMap::new()))?,
    })
}

/// Issue 1215: a managed HTTP server's interpreter and build, chosen as
/// a release of workers' are but stopping at an environment: the
/// source's .venv, or one built from its uv.lock when the build settings
/// say so (by default when there is a lock and no .venv), else none. The
/// build settings are the flags' or a declared release's over the
/// project's `[tool.muru.build]` table, as for workers. A built
/// environment is built on the Python a release of workers' would be
/// (issue 1218), from the source's `.python-version` or
/// `requires-python`, with the build with the GIL asked for when the
/// request names no build, installed where downloads are allowed, else
/// `python3` on PATH; a server takes no `--python` or `python` key. It
/// is not probed, since no Muru workers run on it. With no environment
/// the path is left empty, since the server brings its own command.
fn server_interpreter(
    request: &pb::DeployRequest,
    source: &Path,
    provisioning: &crate::provision::Provisioning,
) -> Result<(PathBuf, crate::model::BuildSpec), String> {
    let table = muru_config::load_project(source)
        .map_err(|error| error.to_string())?
        .map(|(_, table)| table)
        .unwrap_or_default();
    let build = resolve_build(request, &table, source, provisioning)?;
    let venv = source.join(".venv").join("bin").join("python");

    let python = if build.builds && provisioning.active {
        let inputs = muru_provision::Inputs {
            mode: muru_provision::Mode::Daemon,
            flag: None,
            table: None,
            project: source,
            always: true,
            uv: provisioning.uv.as_ref(),
            isolation: &provisioning.isolation,
        };

        installing(provisioning, || muru_provision::locate(&inputs))?.0
    } else if !build.builds && venv.is_file() {
        venv
    } else {
        PathBuf::new()
    };

    Ok((python, build))
}

/// Sections 7.2 and 7.4: check a release's scaling tables, its own and
/// its worker groups', as resolving them would. muructl run, which does
/// not scale, checks a project's with this, so a project that runs
/// there deploys.
pub fn check_scaling(
    release: Option<&muru_config::Scaling>,
    groups: &BTreeMap<String, muru_config::Group>,
    processes: u32,
) -> Result<(), String> {
    resolve_scalings(release, groups, processes).map(|_| ())
}

/// The scaling policies a project's tables give: the default group's,
/// then each named group's by name, checked as `check_scaling` checks
/// them. `muructl serve` scales by them (section 13.9).
pub fn resolve_scalings(
    release: Option<&muru_config::Scaling>,
    groups: &BTreeMap<String, muru_config::Group>,
    processes: u32,
) -> Result<(ScalingSpec, Vec<(String, ScalingSpec)>), String> {
    let (scaling, _) = resolve_scaling(release, processes, "scaling")?;
    let mut resolved = Vec::new();

    for (name, group) in groups {
        let (group_scaling, _) = resolve_scaling(
            group.scaling.as_ref(),
            group.processes.map_or(processes, |value| value as u32),
            &format!("worker group {name}: scaling"),
        )?;
        resolved.push((name.clone(), group_scaling));
    }

    check_idle_host(
        &scaling,
        resolved
            .iter()
            .map(|(name, scaling)| (name.as_str(), scaling)),
    )?;
    Ok((scaling, resolved))
}

/// Section 7.4: a host that stops when idle needs every worker group to
/// scale to zero.
fn check_idle_host<'a>(
    scaling: &ScalingSpec,
    mut groups: impl Iterator<Item = (&'a str, &'a ScalingSpec)>,
) -> Result<(), String> {
    if scaling.host_idle_timeout_ms.is_some()
        && let Some((name, _)) =
            groups.find(|(_, scaling)| scaling.is_static() || scaling.min_workers > 0)
    {
        return Err(format!(
            "scaling.host_idle_timeout needs every worker group to scale to zero, and worker group {name} keeps workers"
        ));
    }

    Ok(())
}

/// An initial count as a deploy gives it (issue 964): a group's own, or
/// the release's, which a named group takes when it is given none.
#[derive(Debug, Clone, Copy)]
enum Initial {
    /// Given for this group, or for the release and its default group.
    Own(u32),
    /// The release's, taken by a named group.
    Releases(u32),
}

/// The count a group starts with, of the `processes` it is declared
/// with: none when no initial count is given or it is the declared one.
/// A group's own count over its `processes` is refused; the release's,
/// which every named group without one takes, is no more than the
/// group's `processes` there.
fn initial_count(
    given: Option<Initial>,
    processes: u32,
    what: &str,
) -> Result<Option<u32>, String> {
    let count = match given {
        None => return Ok(None),
        Some(Initial::Own(0) | Initial::Releases(0)) => {
            return Err("initial processes must be at least 1".to_owned());
        }
        Some(Initial::Own(count)) if count > processes => {
            return Err(format!(
                "{count} initial processes are more than the {processes} {what} is declared with"
            ));
        }
        Some(Initial::Own(count)) => count,
        Some(Initial::Releases(count)) => count.min(processes),
    };

    Ok((count < processes).then_some(count))
}

/// Section 7.2 and 7.4: a scaling table resolved against the defaults of
/// appendix C, with the initial worker count raised to the floor. The
/// spare and target modes need a ceiling; static mode takes no other
/// keys, so a key that does nothing is never written by mistake.
fn resolve_scaling(
    table: Option<&muru_config::Scaling>,
    processes: u32,
    what: &str,
) -> Result<(ScalingSpec, u32), String> {
    let defaults = ScalingSpec::default();
    let Some(table) = table else {
        return Ok((
            ScalingSpec {
                max_workers: processes,
                ..defaults
            },
            processes,
        ));
    };
    let mode = table.mode.unwrap_or(ScalingMode::Static);

    if mode == ScalingMode::Static {
        let only_mode = muru_config::Scaling {
            mode: table.mode,
            advisory: table.advisory,
            ..muru_config::Scaling::default()
        };

        if *table != only_mode {
            return Err(format!(
                "{what}: mode = 'static', the default, takes no other key but advisory"
            ));
        }

        return Ok((
            ScalingSpec {
                max_workers: processes,
                advisory: table.advisory.unwrap_or(false),
                ..defaults
            },
            processes,
        ));
    }

    let Some(max_workers) = table.max_workers else {
        return Err(format!("{what}: mode {} needs max_workers", mode.as_str()));
    };
    let min_workers = table.min_workers.unwrap_or(1);

    if max_workers < min_workers {
        return Err(format!(
            "{what}: max_workers {max_workers} is below min_workers {min_workers}"
        ));
    }

    if processes as usize > max_workers {
        return Err(format!(
            "{what}: processes {processes} is over max_workers {max_workers}"
        ));
    }

    let min_spare = table.min_spare.unwrap_or(1);
    let max_spare = table.max_spare.unwrap_or((max_workers / 4).max(3));

    if mode == ScalingMode::Spare && max_spare < min_spare + 2 {
        return Err(format!(
            "{what}: max_spare must be at least min_spare + 2, so {}",
            min_spare + 2
        ));
    }

    let slot_utilization = table.slot_utilization.unwrap_or(0.7);

    if !(slot_utilization > 0.0 && slot_utilization <= 1.0) {
        return Err(format!(
            "{what}: slot_utilization must be over 0 and at most 1"
        ));
    }

    let duration = |name: &str, text: Option<&String>, default: u64| -> Result<u64, String> {
        match text {
            Some(text) => muru_config::parse_duration(text)
                .map(|value| value.as_millis() as u64)
                .map_err(|error| format!("{what}.{name}: {error}")),
            None => Ok(default),
        }
    };
    let max_step_up = table.max_step_up.unwrap_or(4);
    let churn_budget = table.churn_budget.unwrap_or(6);

    if max_step_up == 0 {
        return Err(format!("{what}: max_step_up must be at least 1"));
    }

    if churn_budget == 0 {
        return Err(format!("{what}: churn_budget must be at least 1"));
    }

    let spec = ScalingSpec {
        mode,
        min_workers: min_workers as u32,
        max_workers: max_workers as u32,
        min_spare: min_spare as u32,
        max_spare: max_spare as u32,
        slot_utilization_percent: (slot_utilization * 100.0).round() as u32,
        wait_p95_ms: match &table.wait_p95 {
            Some(text) => Some(duration("wait_p95", Some(text), 0)?),
            None => None,
        },
        scale_out_window_ms: duration(
            "scale_out_window",
            table.scale_out_window.as_ref(),
            defaults.scale_out_window_ms,
        )?,
        scale_in_window_ms: duration(
            "scale_in_window",
            table.scale_in_window.as_ref(),
            defaults.scale_in_window_ms,
        )?,
        hold_after_growth_ms: duration(
            "hold_after_growth",
            table.hold_after_growth.as_ref(),
            defaults.hold_after_growth_ms,
        )?,
        reap_interval_ms: duration(
            "reap_interval",
            table.reap_interval.as_ref(),
            defaults.reap_interval_ms,
        )?,
        idle_reap_after_ms: duration(
            "idle_reap_after",
            table.idle_reap_after.as_ref(),
            defaults.idle_reap_after_ms,
        )?,
        min_lifetime_ms: match &table.min_lifetime {
            Some(text) => Some(duration("min_lifetime", Some(text), 0)?),
            None => None,
        },
        max_step_up: max_step_up as u32,
        churn_budget: churn_budget as u32,
        advisory: table.advisory.unwrap_or(false),
        host_idle_timeout_ms: match &table.host_idle_timeout {
            Some(text) => Some(duration("host_idle_timeout", Some(text), 0)?),
            None => None,
        },
    };

    if spec.host_idle_timeout_ms.is_some() && spec.min_workers > 0 {
        return Err(format!(
            "{what}: host_idle_timeout needs min_workers = 0, so the group can scale to zero"
        ));
    }

    let initial = processes.max(spec.min_workers);
    Ok((spec, initial))
}

/// A resolved scaling spec as the table that declares it, every key
/// written; none for a fixed count.
fn scaling_table(spec: &ScalingSpec) -> Option<muru_config::Scaling> {
    if spec.is_static() {
        return None;
    }

    let duration = |ms: u64| Some(muru_config::format_duration(Duration::from_millis(ms)));
    Some(muru_config::Scaling {
        mode: Some(spec.mode),
        min_workers: Some(spec.min_workers as usize),
        max_workers: Some(spec.max_workers as usize),
        min_spare: (spec.mode == ScalingMode::Spare).then_some(spec.min_spare as usize),
        max_spare: (spec.mode == ScalingMode::Spare).then_some(spec.max_spare as usize),
        slot_utilization: (spec.mode == ScalingMode::Target)
            .then_some(spec.slot_utilization_percent as f64 / 100.0),
        wait_p95: spec.wait_p95_ms.and_then(duration),
        scale_out_window: duration(spec.scale_out_window_ms),
        scale_in_window: duration(spec.scale_in_window_ms),
        hold_after_growth: duration(spec.hold_after_growth_ms),
        reap_interval: duration(spec.reap_interval_ms),
        idle_reap_after: duration(spec.idle_reap_after_ms),
        min_lifetime: spec.min_lifetime_ms.and_then(duration),
        max_step_up: Some(spec.max_step_up as usize),
        churn_budget: Some(spec.churn_budget as usize),
        advisory: spec.advisory.then_some(true),
        host_idle_timeout: spec.host_idle_timeout_ms.and_then(duration),
    })
}

/// The host name, for export headers.
pub fn hostname() -> String {
    let mut buffer = [0u8; 256];

    // SAFETY: gethostname writes at most `len` bytes into a buffer this
    // frame owns, and returns non-zero rather than overrunning it.

    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };

    if result != 0 {
        return String::new();
    }

    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

fn parse_or<T: std::str::FromStr<Err = muru_config::ParseError>>(
    text: &str,
    default: T,
) -> Result<T, String> {
    if text.is_empty() {
        return Ok(default);
    }

    text.parse()
        .map_err(|error: muru_config::ParseError| error.to_string())
}

/// One variable of an `[env]` table as the spec records it. `scope`
/// says whose table it is, and so which references a template of it
/// takes and whether an input may be its value.
pub fn env_spec_from_table(
    scope: muru_config::templates::Scope,
    name: &str,
    value: &muru_config::EnvValue,
) -> Result<EnvSpec, String> {
    muru_config::check_env_name(name)?;

    Ok(match value {
        muru_config::EnvValue::Input(value) => {
            if scope != muru_config::templates::Scope::COMMAND {
                return Err(muru_config::input_elsewhere(name));
            }

            EnvSpec {
                value: None,
                input: Some(value.input.clone()),
                ..EnvSpec::plain(name, "")
            }
        }
        muru_config::EnvValue::Plain(text) => EnvSpec::plain(name, text),
        muru_config::EnvValue::Place(value) => {
            muru_config::check_env_place(name, &value.place)?;

            EnvSpec {
                value: None,
                place: Some(muru_config::places::env_place_reference(&value.place)),
                ..EnvSpec::plain(name, "")
            }
        }
        muru_config::EnvValue::Template(value) => EnvSpec::templated(scope, name, &value.template)?,
        muru_config::EnvValue::Secret(secret) => {
            let as_file = match secret.deliver.as_deref() {
                None | Some("env") => false,
                Some("file") => true,
                Some(other) => {
                    return Err(format!("env {name}: as must be file or env, not {other:?}"));
                }
            };

            match &secret.secret {
                muru_config::SecretSource::Named(secret) => {
                    muru_config::check_secret_name(secret)
                        .map_err(|error| format!("env {name}: {error}"))?;

                    EnvSpec {
                        value: None,
                        secret_name: Some(secret.clone()),
                        as_file,
                        ..EnvSpec::plain(name, "")
                    }
                }
                muru_config::SecretSource::Stored(stored) => {
                    if stored.store.is_empty() || stored.key.is_empty() {
                        return Err(format!("env {name}: a secret needs a store and a key"));
                    }

                    EnvSpec {
                        value: None,
                        secret_store: Some(stored.store.clone()),
                        secret_key: Some(stored.key.clone()),
                        as_file,
                        ..EnvSpec::plain(name, "")
                    }
                }
            }
        }
    })
}

/// A declared release as the deploy request it stands for.
fn request_from(app: &str, table: &ReleaseTable, source: &str) -> pb::DeployRequest {
    pb::DeployRequest {
        deploy_file: String::new(),
        deploy_file_path: String::new(),
        initial_processes: None,
        group_initial_processes: BTreeMap::new(),
        metadata: table.metadata.clone(),
        app: app.to_owned(),
        source: source.to_owned(),
        planned_source: String::new(),
        stored_source: table
            .source
            .as_ref()
            .and_then(muru_config::Source::stored)
            .filter(|_| source.is_empty())
            .unwrap_or_default()
            .to_owned(),
        override_freeze: false,
        static_dirs: Vec::new(),
        retain_workers: None,
        kind: table
            .kind
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        profile: table
            .profile
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        command: table.command.clone(),
        bind: table
            .bind
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        instances: table.instances,
        readiness_path: table
            .readiness
            .as_ref()
            .and_then(|readiness| readiness.path.clone())
            .unwrap_or_default(),
        readiness_timeout_ms: duration_field(
            table
                .readiness
                .as_ref()
                .and_then(|readiness| readiness.timeout.as_ref()),
        ),
        stop_signal: table.stop_signal.clone().unwrap_or_default(),
        restart: table.restart.as_ref().map(restart_settings_from),
        liveness: table.liveness.as_ref().map(liveness_settings_from),
        wait_services: false,
        entrypoint: table.entrypoint.clone(),
        interface: table
            .interface
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        python: table.python.clone().unwrap_or_default(),
        build_when: table
            .build
            .as_ref()
            .and_then(|build| build.when)
            .map(|when| when.as_str().to_owned())
            .unwrap_or_default(),
        build_extras: table
            .build
            .as_ref()
            .map(|build| build.extras.clone())
            .unwrap_or_default(),
        build_groups: table
            .build
            .as_ref()
            .map(|build| build.groups.clone())
            .unwrap_or_default(),
        bytecode: table
            .bytecode
            .map(|bytecode| bytecode.as_str().to_owned())
            .unwrap_or_default(),
        handoff: table
            .handoff
            .map(|handoff| handoff.as_str().to_owned())
            .unwrap_or_default(),
        build_source_builds: table.build.as_ref().and_then(|build| build.source_builds),
        build_compile_bytecode: table
            .build
            .as_ref()
            .and_then(|build| build.compile_bytecode),
        processes: table.processes.map(|value| value as u32),
        threads: table.threads.map(|value| value as u32),
        sync_threads: table.sync_threads.map(|value| value as u32),
        r#loop: table
            .event_loop
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        concurrency: table.concurrency.map(|value| value as u32),
        preload: table
            .preload
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        hooks: table.hooks.clone().unwrap_or_default(),
        factory: table.factory,
        reflection: table.reflection,
        grpc_web_origins: table.grpc_web_origins.clone(),
        factory_phase: table
            .factory_phase
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        release: String::new(),
        wait: true,
        retain_ms: None,
        hold: false,
        switch_interval_us: table
            .switch_interval
            .as_deref()
            .and_then(|text| muru_config::parse_switch_interval(text).ok()),
        max_requests: table.max_requests,
        max_lifetime_ms: duration_field(table.max_lifetime.as_ref()),
        max_surge: table.max_surge,
        max_unavailable: table.max_unavailable,
        accel_redirect: table.accel_redirect,
        cgi_local_redirect: table.cgi_local_redirect,
        sendfile_roots: table.sendfile_roots.clone(),
        sendfile_header: table.sendfile_header.clone(),
        soft_timeout_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.soft_timeout.as_ref()),
        ),
        hard_timeout_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.hard_timeout.as_ref()),
        ),
        hard_drain_grace_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.hard_drain_grace.as_ref()),
        ),
        shutdown_timeout_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.shutdown_timeout.as_ref()),
        ),
        websocket_drain_grace_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.websocket_drain_grace.as_ref()),
        ),
        exit_grace_ms: duration_field(table.timeouts.as_ref().and_then(|t| t.exit_grace.as_ref())),
        loop_stall_timeout_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.loop_stall_timeout.as_ref()),
        ),
        gil_stall_timeout_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.gil_stall_timeout.as_ref()),
        ),
        start_timeout_ms: duration_field(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.start_timeout.as_ref()),
        ),
        memory_measure: table
            .memory
            .as_ref()
            .and_then(|memory| memory.measure)
            .map(|measure| measure.as_str().to_owned())
            .unwrap_or_default(),
        memory_soft_limit: size_field(table.memory.as_ref().and_then(|m| m.soft_limit.as_ref())),
        memory_soft_for_ms: duration_field(table.memory.as_ref().and_then(|m| m.soft_for.as_ref())),
        memory_reclaim_first: table.memory.as_ref().and_then(|m| m.reclaim_first),
        memory_hard_limit: size_field(table.memory.as_ref().and_then(|m| m.hard_limit.as_ref())),
        memory_check_interval_ms: duration_field(
            table
                .memory
                .as_ref()
                .and_then(|m| m.check_interval.as_ref()),
        ),
        env: table
            .env
            .iter()
            .map(|(name, value)| match value {
                muru_config::EnvValue::Plain(text) => pb::EnvEntry {
                    name: name.clone(),
                    value: text.clone(),
                    ..Default::default()
                },
                muru_config::EnvValue::Secret(secret) => {
                    let as_file = secret.deliver.as_deref() == Some("file");

                    match &secret.secret {
                        muru_config::SecretSource::Named(secret) => pb::EnvEntry {
                            name: name.clone(),
                            secret: secret.clone(),
                            as_file,
                            ..Default::default()
                        },
                        muru_config::SecretSource::Stored(stored) => pb::EnvEntry {
                            name: name.clone(),
                            secret_store: stored.store.clone(),
                            secret_key: stored.key.clone(),
                            as_file,
                            ..Default::default()
                        },
                    }
                }
                muru_config::EnvValue::Place(value) => pb::EnvEntry {
                    name: name.clone(),
                    place: value.place.clone(),
                    ..Default::default()
                },
                muru_config::EnvValue::Template(value) => pb::EnvEntry {
                    name: name.clone(),
                    template: value.template.clone(),
                    ..Default::default()
                },
                muru_config::EnvValue::Input(value) => pb::EnvEntry {
                    name: name.clone(),
                    input: value.input.clone(),
                    ..Default::default()
                },
            })
            .collect(),
    }
}

/// A size a table writes, as bytes for a request; one that does not
/// parse is left out, and the validation of the declared release
/// reports it.
fn size_field(text: Option<&String>) -> Option<u64> {
    text.and_then(|text| muru_config::parse_size(text).ok())
}

/// A duration a table writes, as milliseconds for a request; one that
/// does not parse is left out, and the validation of the declared
/// release reports it.
fn duration_field(text: Option<&String>) -> Option<u64> {
    text.and_then(|text| muru_config::parse_duration(text).ok())
        .map(|duration| duration.as_millis() as u64)
}

/// A recorded spec's source as a table names it: the stored source it
/// runs from, by its digest, else its directory.
fn source_of(spec: &ReleaseSpec) -> Option<muru_config::Source> {
    Some(match &spec.stored {
        Some(digest) => muru_config::Source::Stored(muru_config::StoredSource {
            stored: digest.clone(),
        }),
        None => spec.source.display().to_string().into(),
    })
}

/// A recorded spec as the table that declares it, every key written so
/// the file means the same thing without the source's [tool.muru].
fn table_from(spec: &ReleaseSpec) -> ReleaseTable {
    // Section 9.9: a managed HTTP release writes its server keys and
    // the few settings that apply to it.

    if let Some(http) = &spec.http {
        return ReleaseTable {
            kind: Some(muru_config::ReleaseKind::Http),
            profile: Some(http.profile),
            command: http.command.clone(),
            cwd: spec
                .stored
                .is_none()
                .then(|| spec.source.display().to_string()),
            source: source_of(spec).filter(|_| spec.stored.is_some()),
            bind: Some(http.bind),
            instances: Some(http.instances),
            readiness: Some(muru_config::Readiness {
                path: http.readiness_path.clone(),
                timeout: Some(format_ms(http.readiness_timeout_ms)),
            }),
            restart: Some(restart_table_of(&http.restart)),
            liveness: http.liveness.as_ref().map(liveness_table_of),
            memory: spec.memory.instance_table(),
            stop_signal: http.stop_signal.clone(),
            max_body_size: spec.limits.max_body_size_text(),
            websocket_max_message_size: spec.limits.websocket_size_text(),
            timeouts: with_served(
                Some(muru_config::Timeouts {
                    shutdown_timeout: Some(format_ms(spec.timeouts.shutdown_timeout_ms)),
                    ..muru_config::Timeouts::default()
                }),
                &spec.limits,
            ),
            env: env_table_from(&spec.env),
            error_pages: spec.error_pages.clone(),
            error_override: spec.error_override.clone(),
            maintenance: spec.maintenance.clone(),
            metadata: spec.metadata.clone(),
            ..ReleaseTable::default()
        };
    }

    ReleaseTable {
        metadata: spec.metadata.clone(),
        kind: None,
        profile: None,
        command: Vec::new(),
        cwd: None,
        bind: None,
        restart: None,
        liveness: None,
        instances: None,
        readiness: None,
        stop_signal: None,
        source: source_of(spec),
        entrypoint: spec.entrypoint.clone(),
        interface: Some(spec.interface),
        reflection: spec.reflection.then_some(true),
        handoff: spec.handoff,
        grpc_web_origins: spec.grpc_web_origins.clone(),
        factory: spec.factory.map(|_| true),
        factory_phase: spec.factory,
        python: Some(spec.python.display().to_string()),
        build: Some(muru_config::Build {
            when: Some(spec.build.when),
            extras: spec.build.extras.clone(),
            groups: spec.build.groups.clone(),
            source_builds: Some(spec.build.source_builds),
            compile_bytecode: Some(spec.build.compile_bytecode),
        }),
        bytecode: Some(spec.bytecode.mode),
        processes: Some(spec.processes as usize),
        threads: Some(spec.threads as usize),
        sync_threads: Some(spec.sync_threads as usize),
        event_loop: Some(spec.event_loop),
        concurrency: Some(spec.concurrency as usize),
        max_queued_requests: (spec.max_queued_requests > 0)
            .then_some(spec.max_queued_requests as usize),
        scaling: scaling_table(&spec.scaling),
        preload: Some(spec.preload),
        hooks: spec.hooks.clone(),
        preload_modules: (!spec.preload_modules.is_empty()).then(|| spec.preload_modules.clone()),
        instrumentation: (!spec.instrumentation.is_empty()).then(|| spec.instrumentation.clone()),
        lazy_imports: spec.lazy_imports.then_some(true),
        import_report: spec.import_report.then_some(true),
        groups: spec
            .groups
            .iter()
            .map(|group| {
                (
                    group.name.clone(),
                    GroupTable {
                        paths: group.paths.clone(),
                        mounts: group.mounts.clone(),
                        matches: (!group.client_class.is_empty()
                            || !group.host.is_empty()
                            || !group.method.is_empty())
                        .then(|| muru_config::GroupMatch {
                            client_class: group.client_class.clone(),
                            host: group.host.clone(),
                            method: group.method.clone(),
                        }),
                        optional: group.optional.then_some(true),
                        processes: Some(group.processes as usize),
                        threads: Some(group.threads as usize),
                        sync_threads: Some(group.sync_threads as usize),
                        event_loop: Some(group.event_loop),
                        concurrency: Some(group.concurrency as usize),
                        max_queued_requests: (group.max_queued_requests
                            != spec.max_queued_requests)
                            .then_some(group.max_queued_requests as usize),
                        scaling: scaling_table(&group.scaling),
                        timeouts: with_served(group.timeouts.table(), &group.limits),
                        memory: group.memory.as_ref().map(crate::model::MemoryPolicy::table),
                        switch_interval: group
                            .switch_interval_us
                            .map(muru_config::format_switch_interval),
                        max_requests: group.max_requests,
                        max_lifetime: group.max_lifetime_ms.map(format_ms),
                        max_surge: group.max_surge,
                        max_unavailable: group.max_unavailable,
                    },
                )
            })
            .collect(),
        static_dirs: spec.static_dirs.iter().map(StaticSpec::table).collect(),
        requests: spec.requests.clone(),
        rewrite: spec.rewrite.clone(),
        mounts: spec
            .mounts
            .iter()
            .map(|mount| {
                (
                    mount.name.clone(),
                    MountTable {
                        path: mount.path.clone(),
                        entrypoint: mount.entrypoint.clone(),
                        interface: Some(mount.interface),
                        internal: mount.internal.then_some(true),
                        accept_redirects_from: mount.accept_redirects_from.clone(),
                        accel_redirect: (mount.accel_redirect != spec.accel_redirect)
                            .then_some(mount.accel_redirect),
                        cgi_local_redirect: (mount.cgi_local_redirect != spec.cgi_local_redirect)
                            .then_some(mount.cgi_local_redirect),
                        sendfile_roots: (mount.sendfile_roots != spec.sendfile_roots)
                            .then(|| mount.sendfile_roots.clone()),
                        sendfile_header: (mount.sendfile_header != spec.sendfile_header)
                            .then(|| mount.sendfile_header.clone())
                            .flatten(),
                        threads: mount.threads,
                        concurrency: mount.concurrency.map(|value| value as usize),
                        max_connections: mount.max_connections.map(|value| value as usize),
                        handoff: mount.handoff,
                        tracing_middleware: None,
                    },
                )
            })
            .collect(),
        logging: (spec.logging != muru_config::PythonLogging::default()).then(|| {
            muru_config::Logging {
                python: Some(spec.logging.clone()),
            }
        }),
        switch_interval: spec
            .switch_interval_us
            .map(muru_config::format_switch_interval),
        max_requests: spec.max_requests,
        max_lifetime: spec
            .max_lifetime_ms
            .map(|ms| muru_config::format_duration(Duration::from_millis(ms))),
        max_surge: Some(spec.max_surge),
        max_unavailable: Some(spec.max_unavailable),
        max_body_size: spec.limits.max_body_size_text(),
        websocket_max_message_size: spec.limits.websocket_size_text(),
        timeouts: with_served(
            (spec.timeouts != crate::model::WorkerTimeouts::default()).then(|| {
                muru_config::Timeouts {
                    soft_timeout: spec
                        .timeouts
                        .soft_timeout_ms
                        .map(|ms| muru_config::format_duration(Duration::from_millis(ms))),
                    hard_timeout: spec
                        .timeouts
                        .hard_timeout_ms
                        .map(|ms| muru_config::format_duration(Duration::from_millis(ms))),
                    hard_drain_grace: Some(muru_config::format_duration(Duration::from_millis(
                        spec.timeouts.hard_drain_grace_ms,
                    ))),
                    shutdown_timeout: Some(muru_config::format_duration(Duration::from_millis(
                        spec.timeouts.shutdown_timeout_ms,
                    ))),
                    websocket_drain_grace: Some(muru_config::format_duration(
                        Duration::from_millis(spec.timeouts.websocket_drain_grace_ms),
                    )),
                    exit_grace: Some(muru_config::format_duration(Duration::from_millis(
                        spec.timeouts.exit_grace_ms,
                    ))),
                    loop_stall_timeout: Some(muru_config::format_duration(Duration::from_millis(
                        spec.timeouts.loop_stall_timeout_ms,
                    ))),
                    gil_stall_timeout: Some(muru_config::format_duration(Duration::from_millis(
                        spec.timeouts.gil_stall_timeout_ms,
                    ))),
                    start_timeout: Some(muru_config::format_duration(Duration::from_millis(
                        spec.timeouts.start_timeout_ms,
                    ))),
                    ..muru_config::Timeouts::default()
                }
            }),
            &spec.limits,
        ),
        env: env_table_from(&spec.env),
        memory: (spec.memory != crate::model::MemoryPolicy::default()).then(|| {
            muru_config::Memory {
                measure: Some(spec.memory.measure),
                soft_limit: spec.memory.soft_limit.map(muru_config::format_size),
                soft_for: Some(muru_config::format_duration(Duration::from_millis(
                    spec.memory.soft_for_ms,
                ))),
                reclaim_first: Some(spec.memory.reclaim_first),
                hard_limit: spec.memory.hard_limit.map(muru_config::format_size),
                check_interval: Some(muru_config::format_duration(Duration::from_millis(
                    spec.memory.check_interval_ms,
                ))),
            }
        }),
        accel_redirect: spec.accel_redirect.then_some(true),
        cgi_local_redirect: spec.cgi_local_redirect.then_some(true),
        sendfile_roots: spec.sendfile_roots.clone(),
        sendfile_header: spec.sendfile_header.clone(),
        error_pages: spec.error_pages.clone(),
        error_override: spec.error_override.clone(),
        maintenance: spec.maintenance.clone(),
        commands: commands_table_from(&spec.commands),
        services: spec.services.clone(),
    }
}

/// The environment as the table that declares it, secrets as references
/// and a template as written, without the entries it is laid over, which
/// the tables they came from still give.
pub(crate) fn env_table_from(env: &[EnvSpec]) -> BTreeMap<String, muru_config::EnvValue> {
    env.iter()
        .map(|entry| {
            if let Some(template) = &entry.template {
                return (
                    entry.name.clone(),
                    muru_config::EnvValue::Template(muru_config::TemplateValue {
                        template: template.clone(),
                    }),
                );
            }

            if let Some(place) = &entry.place {
                let place = place.strip_suffix(':').unwrap_or(place).to_owned();

                return (
                    entry.name.clone(),
                    muru_config::EnvValue::Place(muru_config::PlaceValue { place }),
                );
            }

            if let Some(input) = &entry.input {
                return (
                    entry.name.clone(),
                    muru_config::EnvValue::Input(muru_config::InputValue {
                        input: input.clone(),
                    }),
                );
            }

            let deliver = entry.as_file.then(|| "file".to_owned());

            let value = match (&entry.secret_name, &entry.secret_store, &entry.secret_key) {
                (Some(secret), _, _) => muru_config::EnvValue::Secret(muru_config::SecretValue {
                    secret: muru_config::SecretSource::Named(secret.clone()),
                    deliver,
                }),
                (None, Some(store), Some(key)) => {
                    muru_config::EnvValue::Secret(muru_config::SecretValue {
                        secret: muru_config::SecretSource::Stored(muru_config::SecretRef {
                            store: store.clone(),
                            key: key.clone(),
                        }),
                        deliver,
                    })
                }
                _ => muru_config::EnvValue::Plain(entry.value.clone().unwrap_or_default()),
            };

            (entry.name.clone(), value)
        })
        .collect()
}

/// Section 7.6: a soft timeout is a duration, and the hard timeout, the
/// backstop for a request the soft timeout could not interrupt, must
/// exceed it by at least 5 s. A start may take no less than 1 s.
pub fn check_timeouts(timeouts: &crate::model::WorkerTimeouts) -> Result<(), String> {
    if timeouts.soft_timeout_ms == Some(0) {
        return Err("soft_timeout must be longer than nothing".to_owned());
    }

    if timeouts.loop_stall_timeout_ms == 0 {
        return Err("loop_stall_timeout must be longer than nothing".to_owned());
    }

    if timeouts.gil_stall_timeout_ms == 0 {
        return Err("gil_stall_timeout must be longer than nothing".to_owned());
    }

    if timeouts.start_timeout_ms < 1_000 {
        return Err("start_timeout must be at least 1s".to_owned());
    }

    if let (Some(soft), Some(hard)) = (timeouts.soft_timeout_ms, timeouts.hard_timeout_ms)
        && hard < soft + 5_000
    {
        return Err("hard_timeout must exceed soft_timeout by at least 5s".to_owned());
    }

    Ok(())
}

/// Section 9.9: a managed HTTP release's server settings as one phrase,
/// or `workers` for a release with none.
fn describe_http(http: Option<&HttpServerSpec>) -> String {
    let Some(http) = http else {
        return "workers".to_owned();
    };

    format!(
        "{} {:?} bind {} instances {} readiness {}/{}{} restart {}{}",
        http.profile.as_str(),
        http.command,
        http.bind.as_str(),
        http.instances,
        http.readiness_path.as_deref().unwrap_or("any"),
        format_ms(http.readiness_timeout_ms),
        http.stop_signal
            .as_ref()
            .map(|signal| format!(" stop {signal}"))
            .unwrap_or_default(),
        http.restart.describe(),
        http.liveness
            .as_ref()
            .map(|liveness| format!(" liveness {}", liveness.describe()))
            .unwrap_or_default()
    )
}

/// What a release runs, for the report: entrypoint, processes by threads
/// and the source.
pub fn describe(spec: &ReleaseSpec) -> String {
    if let Some(http) = &spec.http {
        return format!("{} in {}", http.describe(), spec.source.display());
    }

    format!(
        "{} {}x{} from {}{}",
        spec.entrypoint,
        spec.processes,
        spec.threads,
        spec.source.display(),
        if spec.scaling.is_static() {
            String::new()
        } else {
            format!(", scaling {}", spec.scaling.describe())
        }
    )
}

/// The settings two specs differ on, each as `NAME VALUE, recorded VALUE`.
#[derive(Default)]
struct Differences(Vec<String>);

impl Differences {
    /// Note a setting whose values differ. One whose text is the same for
    /// both, since the text leaves out what differs, is named alone, so
    /// that no difference goes unsaid (issue 1480).
    fn compare<T: PartialEq + ?Sized>(
        &mut self,
        name: &str,
        declared: &T,
        recorded: &T,
        text: impl Fn(&T) -> String,
    ) {
        if declared == recorded {
            return;
        }

        let (declared, recorded) = (text(declared), text(recorded));

        self.0.push(if declared == recorded {
            name.to_owned()
        } else {
            format!("{name} {declared}, recorded {recorded}")
        });
    }

    /// Note scaling that differs, each given with the count of processes.
    /// The bounds of a fixed count are made from the count, so where that
    /// differs, which is said of it, they are not a difference of their
    /// own.
    fn compare_scaling(
        &mut self,
        (declared, processes): (&crate::model::ScalingSpec, u32),
        (recorded, recorded_processes): (&crate::model::ScalingSpec, u32),
    ) {
        let mut declared = declared.clone();

        if declared.is_static() && recorded.is_static() && processes != recorded_processes {
            declared.min_workers = recorded.min_workers;
            declared.max_workers = recorded.max_workers;
            declared.min_spare = recorded.min_spare;
            declared.max_spare = recorded.max_spare;
        }

        self.compare(
            "scaling",
            &declared,
            recorded,
            crate::model::ScalingSpec::describe,
        );
    }

    /// Note what differs in tables that have names, a release's worker
    /// groups or its mounts: each setting of one that both have, by
    /// `settings`, and one that only one of them has as `describe` gives
    /// it.
    fn compare_named<T: PartialEq>(
        &mut self,
        kind: &str,
        declared: &[T],
        recorded: &[T],
        name: impl Fn(&T) -> &str,
        describe: impl Fn(&T) -> String,
        settings: impl Fn(&T, &T) -> Vec<String>,
    ) {
        let find = |among: &[T], wanted: &str| among.iter().position(|one| name(one) == wanted);

        for one in declared {
            match find(recorded, name(one)) {
                Some(at) => self.0.extend(
                    settings(one, &recorded[at])
                        .into_iter()
                        .map(|setting| format!("{kind} {}: {setting}", name(one))),
                ),
                None => self
                    .0
                    .push(format!("{kind} {}, recorded none", describe(one))),
            }
        }

        for one in recorded {
            if find(declared, name(one)).is_none() {
                self.0.push(format!(
                    "{kind} {} none, recorded {}",
                    name(one),
                    describe(one)
                ));
            }
        }
    }
}

/// The settings on which a worker group differs from the recorded one.
/// The fields are taken apart, so that one added to a group has to be
/// compared here.
fn group_differences(declared: &GroupSpec, recorded: &GroupSpec) -> Vec<String> {
    let GroupSpec {
        name: _,
        paths,
        mounts,
        client_class,
        host,
        method,
        optional,
        processes,
        threads,
        sync_threads,
        event_loop,
        concurrency,
        max_queued_requests,
        scaling,
        timeouts,
        limits,
        memory,
        switch_interval_us,
        max_requests,
        max_lifetime_ms,
        max_surge,
        max_unavailable,
        initial_processes,
    } = declared;
    let crate::model::GroupTimeouts {
        soft_timeout_ms,
        hard_timeout_ms,
        hard_drain_grace_ms,
        loop_stall_timeout_ms,
        gil_stall_timeout_ms,
        start_timeout_ms,
    } = timeouts;
    let list = |every: &'static str| {
        move |values: &Vec<String>| {
            if values.is_empty() {
                every.to_owned()
            } else {
                values.join(" ")
            }
        }
    };
    let own_ms = |ms: &Option<u64>| ms.map_or_else(releases_own, |ms| describe_ms(Some(ms)));
    let mut found = Differences::default();

    found.compare("paths", paths, &recorded.paths, list("every path"));
    found.compare("mounts", mounts, &recorded.mounts, list("every mount"));
    found.compare(
        "client_class",
        client_class,
        &recorded.client_class,
        list("every class"),
    );
    found.compare("host", host, &recorded.host, list("every host"));
    found.compare("method", method, &recorded.method, list("every method"));
    found.compare("optional", optional, &recorded.optional, bool::to_string);
    found.compare("processes", processes, &recorded.processes, u32::to_string);
    found.compare("threads", threads, &recorded.threads, u32::to_string);
    found.compare(
        "sync_threads",
        sync_threads,
        &recorded.sync_threads,
        u32::to_string,
    );
    found.compare(
        "loop",
        event_loop,
        &recorded.event_loop,
        muru_config::EventLoop::to_string,
    );
    found.compare(
        "concurrency",
        concurrency,
        &recorded.concurrency,
        u32::to_string,
    );
    found.compare(
        "max_queued_requests",
        max_queued_requests,
        &recorded.max_queued_requests,
        |count| describe_queued(*count),
    );
    found.compare_scaling(
        (scaling, *processes),
        (&recorded.scaling, recorded.processes),
    );

    for (name, declared, recorded) in [
        (
            "soft_timeout",
            soft_timeout_ms,
            &recorded.timeouts.soft_timeout_ms,
        ),
        (
            "hard_timeout",
            hard_timeout_ms,
            &recorded.timeouts.hard_timeout_ms,
        ),
        (
            "hard_drain_grace",
            hard_drain_grace_ms,
            &recorded.timeouts.hard_drain_grace_ms,
        ),
        (
            "loop_stall_timeout",
            loop_stall_timeout_ms,
            &recorded.timeouts.loop_stall_timeout_ms,
        ),
        (
            "gil_stall_timeout",
            gil_stall_timeout_ms,
            &recorded.timeouts.gil_stall_timeout_ms,
        ),
        (
            "start_timeout",
            start_timeout_ms,
            &recorded.timeouts.start_timeout_ms,
        ),
        ("max_lifetime", max_lifetime_ms, &recorded.max_lifetime_ms),
    ] {
        found.compare(name, declared, recorded, own_ms);
    }

    found.compare("limits", limits, &recorded.limits, |limits| {
        if limits.is_empty() {
            releases_own()
        } else {
            limits.describe()
        }
    });
    found.compare("memory", memory, &recorded.memory, |memory| {
        memory.as_ref().map_or_else(releases_own, describe_memory)
    });
    found.compare(
        "switch_interval",
        switch_interval_us,
        &recorded.switch_interval_us,
        |us| us.map_or_else(releases_own, |us| describe_switch_interval(Some(us))),
    );
    found.compare(
        "max_requests",
        max_requests,
        &recorded.max_requests,
        own_count,
    );
    found.compare("max_surge", max_surge, &recorded.max_surge, own_count);
    found.compare(
        "max_unavailable",
        max_unavailable,
        &recorded.max_unavailable,
        own_count,
    );
    found.compare(
        "initial_processes",
        initial_processes,
        &recorded.initial_processes,
        |count| count.map_or_else(|| "not set".to_owned(), |count| count.to_string()),
    );
    found.0
}

/// What a group has where it sets nothing of its own.
fn releases_own() -> String {
    "the release's".to_owned()
}

/// A count of a group's own, or whose it is.
fn own_count<T: ToString>(count: &Option<T>) -> String {
    count.as_ref().map_or_else(releases_own, T::to_string)
}

/// The settings on which a mount differs from the recorded one, its
/// fields taken apart as a group's are.
fn mount_settings_differences(declared: &MountSpec, recorded: &MountSpec) -> Vec<String> {
    let MountSpec {
        name: _,
        path,
        entrypoint,
        interface,
        internal,
        accept_redirects_from,
        accel_redirect,
        cgi_local_redirect,
        concurrency,
        max_connections,
        sendfile_roots,
        sendfile_header,
        threads,
        handoff,
    } = declared;
    let list = |values: &Vec<String>| {
        if values.is_empty() {
            "none".to_owned()
        } else {
            values.join(" ")
        }
    };
    let count = |count: &Option<u32>| {
        count.map_or_else(|| "the default".to_owned(), |count| count.to_string())
    };
    let mut found = Differences::default();

    found.compare("path", path, &recorded.path, String::clone);
    found.compare(
        "entrypoint",
        entrypoint,
        &recorded.entrypoint,
        String::clone,
    );
    found.compare("interface", interface, &recorded.interface, |interface| {
        interface.to_string()
    });
    found.compare("internal", internal, &recorded.internal, bool::to_string);
    found.compare(
        "accept_redirects_from",
        accept_redirects_from,
        &recorded.accept_redirects_from,
        list,
    );
    found.compare(
        "accel_redirect",
        accel_redirect,
        &recorded.accel_redirect,
        bool::to_string,
    );
    found.compare(
        "cgi_local_redirect",
        cgi_local_redirect,
        &recorded.cgi_local_redirect,
        bool::to_string,
    );
    found.compare("concurrency", concurrency, &recorded.concurrency, count);
    found.compare(
        "max_connections",
        max_connections,
        &recorded.max_connections,
        count,
    );
    found.compare(
        "sendfile_roots",
        sendfile_roots,
        &recorded.sendfile_roots,
        list,
    );
    found.compare(
        "sendfile_header",
        sendfile_header,
        &recorded.sendfile_header,
        |header| header.clone().unwrap_or_else(|| "none".to_owned()),
    );
    found.compare("threads", threads, &recorded.threads, |threads| {
        threads.map_or_else(
            || "the shared pool".to_owned(),
            |threads| threads.describe(),
        )
    });
    found.compare("handoff", handoff, &recorded.handoff, |handoff| {
        handoff.map_or_else(|| "none".to_owned(), |handoff| handoff.to_string())
    });
    found.0
}

/// The fields two specs that are not equal differ in, by the names they
/// are stored under: what is said when nothing else names the difference
/// (issue 1480). What a release records of its making is no setting, and
/// the build and bytecode settings are compared one by one.
fn differing_fields(declared: &ReleaseSpec, recorded: &ReleaseSpec) -> Vec<String> {
    let fields = |spec: &ReleaseSpec| match serde_json::to_value(spec) {
        Ok(serde_json::Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    let (declared, recorded) = (fields(declared), fields(recorded));
    let names: std::collections::BTreeSet<&String> =
        declared.keys().chain(recorded.keys()).collect();

    names
        .into_iter()
        .filter(|name| !["layers", "interpreter", "build", "bytecode"].contains(&name.as_str()))
        .filter(|name| declared.get(*name) != recorded.get(*name))
        .cloned()
        .collect()
}

/// The settings on which a declared spec differs from a recorded one,
/// never none for two that are not equal.
fn differences(declared: &ReleaseSpec, recorded: &ReleaseSpec) -> Vec<String> {
    let mut found = Vec::new();
    let mut compare = |name: &str, declared: String, recorded: String| {
        if declared != recorded {
            found.push(format!("{name} {declared}, recorded {recorded}"));
        }
    };

    compare(
        "source",
        declared.source.display().to_string(),
        recorded.source.display().to_string(),
    );
    compare(
        "server",
        describe_http(declared.http.as_ref()),
        describe_http(recorded.http.as_ref()),
    );
    compare(
        "entrypoint",
        declared.entrypoint.clone(),
        recorded.entrypoint.clone(),
    );
    compare(
        "metadata",
        format!("{:?}", declared.metadata),
        format!("{:?}", recorded.metadata),
    );
    compare(
        "interface",
        declared.interface.to_string(),
        recorded.interface.to_string(),
    );
    compare(
        "python",
        declared.python.display().to_string(),
        recorded.python.display().to_string(),
    );
    compare(
        "processes",
        declared.processes.to_string(),
        recorded.processes.to_string(),
    );
    compare(
        "threads",
        declared.threads.to_string(),
        recorded.threads.to_string(),
    );
    compare(
        "sync_threads",
        declared.sync_threads.to_string(),
        recorded.sync_threads.to_string(),
    );
    compare(
        "loop",
        declared.event_loop.to_string(),
        recorded.event_loop.to_string(),
    );
    compare(
        "concurrency",
        declared.concurrency.to_string(),
        recorded.concurrency.to_string(),
    );
    compare(
        "max_queued_requests",
        describe_queued(declared.max_queued_requests),
        describe_queued(recorded.max_queued_requests),
    );
    compare(
        "preload",
        declared.preload.to_string(),
        recorded.preload.to_string(),
    );
    compare(
        "hooks",
        declared.hooks.clone().unwrap_or_default(),
        recorded.hooks.clone().unwrap_or_default(),
    );
    compare(
        "preload_modules",
        declared.preload_modules.join(", "),
        recorded.preload_modules.join(", "),
    );
    compare(
        "lazy_imports",
        declared.lazy_imports.to_string(),
        recorded.lazy_imports.to_string(),
    );
    compare(
        "import_report",
        declared.import_report.to_string(),
        recorded.import_report.to_string(),
    );
    compare(
        "instrumentation",
        serde_json::to_string(&declared.instrumentation).unwrap_or_default(),
        serde_json::to_string(&recorded.instrumentation).unwrap_or_default(),
    );
    compare(
        "commands",
        serde_json::to_string(&declared.commands).unwrap_or_default(),
        serde_json::to_string(&recorded.commands).unwrap_or_default(),
    );
    compare(
        "services",
        serde_json::to_string(&declared.services).unwrap_or_default(),
        serde_json::to_string(&recorded.services).unwrap_or_default(),
    );
    compare(
        "reflection",
        declared.reflection.to_string(),
        recorded.reflection.to_string(),
    );
    compare(
        "handoff",
        declared
            .handoff
            .map(|handoff| handoff.to_string())
            .unwrap_or_default(),
        recorded
            .handoff
            .map(|handoff| handoff.to_string())
            .unwrap_or_default(),
    );
    compare(
        "grpc_web_origins",
        declared.grpc_web_origins.join(", "),
        recorded.grpc_web_origins.join(", "),
    );
    compare(
        "factory",
        declared
            .factory
            .map(|phase| phase.to_string())
            .unwrap_or_default(),
        recorded
            .factory
            .map(|phase| phase.to_string())
            .unwrap_or_default(),
    );
    compare(
        "static",
        describe_static(&declared.static_dirs),
        describe_static(&recorded.static_dirs),
    );
    compare(
        "requests",
        crate::requests::describe(&declared.requests),
        crate::requests::describe(&recorded.requests),
    );
    compare(
        "rewrite",
        crate::requests::describe_rewrite(&declared.rewrite),
        crate::requests::describe_rewrite(&recorded.rewrite),
    );
    compare(
        "accel_redirect",
        declared.accel_redirect.to_string(),
        recorded.accel_redirect.to_string(),
    );
    compare(
        "cgi_local_redirect",
        declared.cgi_local_redirect.to_string(),
        recorded.cgi_local_redirect.to_string(),
    );
    compare(
        "sendfile_roots",
        declared.sendfile_roots.join(", "),
        recorded.sendfile_roots.join(", "),
    );
    compare(
        "sendfile_header",
        declared.sendfile_header.clone().unwrap_or_default(),
        recorded.sendfile_header.clone().unwrap_or_default(),
    );

    // Issue 1030: the places the source declares, which a changed
    // project file changes under a release id that stayed the same.

    let places = |spec: &ReleaseSpec| {
        spec.places
            .iter()
            .map(|(name, declaration)| {
                format!(
                    "{name} = {}",
                    declaration.default().unwrap_or("(no default)")
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    compare("places", places(declared), places(recorded));

    // Issue 1042: the vars it declares, likewise.

    let vars = |spec: &ReleaseSpec| {
        spec.vars
            .iter()
            .map(|(name, declaration)| match declaration.default() {
                Some(value) => format!("{name} = {value:?}"),
                None => format!("{name} (no value)"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    compare("vars", vars(declared), vars(recorded));
    compare(
        "max_requests",
        declared
            .max_requests
            .map(|value| value.to_string())
            .unwrap_or_else(|| "off".to_owned()),
        recorded
            .max_requests
            .map(|value| value.to_string())
            .unwrap_or_else(|| "off".to_owned()),
    );
    compare(
        "switch_interval",
        describe_switch_interval(declared.switch_interval_us),
        describe_switch_interval(recorded.switch_interval_us),
    );
    compare(
        "max_lifetime",
        describe_ms(declared.max_lifetime_ms),
        describe_ms(recorded.max_lifetime_ms),
    );
    compare(
        "max_surge",
        declared.swap().0.to_string(),
        recorded.swap().0.to_string(),
    );
    compare(
        "max_unavailable",
        declared.swap().1.to_string(),
        recorded.swap().1.to_string(),
    );
    compare(
        "request limits",
        declared.limits.describe(),
        recorded.limits.describe(),
    );
    compare(
        "soft_timeout",
        describe_ms(declared.timeouts.soft_timeout_ms),
        describe_ms(recorded.timeouts.soft_timeout_ms),
    );
    compare(
        "hard_timeout",
        describe_ms(declared.timeouts.hard_timeout_ms),
        describe_ms(recorded.timeouts.hard_timeout_ms),
    );
    compare(
        "hard_drain_grace",
        describe_ms(Some(declared.timeouts.hard_drain_grace_ms)),
        describe_ms(Some(recorded.timeouts.hard_drain_grace_ms)),
    );
    compare(
        "shutdown_timeout",
        describe_ms(Some(declared.timeouts.shutdown_timeout_ms)),
        describe_ms(Some(recorded.timeouts.shutdown_timeout_ms)),
    );
    compare(
        "websocket_drain_grace",
        describe_ms(Some(declared.timeouts.websocket_drain_grace_ms)),
        describe_ms(Some(recorded.timeouts.websocket_drain_grace_ms)),
    );
    compare(
        "exit_grace",
        describe_ms(Some(declared.timeouts.exit_grace_ms)),
        describe_ms(Some(recorded.timeouts.exit_grace_ms)),
    );
    compare(
        "loop_stall_timeout",
        describe_ms(Some(declared.timeouts.loop_stall_timeout_ms)),
        describe_ms(Some(recorded.timeouts.loop_stall_timeout_ms)),
    );
    compare(
        "gil_stall_timeout",
        describe_ms(Some(declared.timeouts.gil_stall_timeout_ms)),
        describe_ms(Some(recorded.timeouts.gil_stall_timeout_ms)),
    );
    compare(
        "start_timeout",
        describe_ms(Some(declared.timeouts.start_timeout_ms)),
        describe_ms(Some(recorded.timeouts.start_timeout_ms)),
    );
    compare(
        "memory",
        describe_memory(&declared.memory),
        describe_memory(&recorded.memory),
    );
    compare(
        "env",
        describe_env(&declared.env),
        describe_env(&recorded.env),
    );
    compare(
        "error_pages",
        describe_error_pages(&declared.error_pages),
        describe_error_pages(&recorded.error_pages),
    );
    compare(
        "error_override",
        describe_error_override(declared.error_override.as_ref()),
        describe_error_override(recorded.error_override.as_ref()),
    );
    compare(
        "maintenance",
        describe_maintenance(declared.maintenance.as_ref()),
        describe_maintenance(recorded.maintenance.as_ref()),
    );

    // Section 8.2: the build and bytecode settings, each key on its own,
    // as the spec's equality compares them.

    compare(
        "build.when",
        declared.build.when.as_str().to_owned(),
        recorded.build.when.as_str().to_owned(),
    );
    compare(
        "build.extras",
        declared.build.extras.join(", "),
        recorded.build.extras.join(", "),
    );
    compare(
        "build.groups",
        declared.build.groups.join(", "),
        recorded.build.groups.join(", "),
    );
    compare(
        "build.source_builds",
        declared.build.source_builds.to_string(),
        recorded.build.source_builds.to_string(),
    );
    compare(
        "build.compile_bytecode",
        declared.build.compile_bytecode.to_string(),
        recorded.build.compile_bytecode.to_string(),
    );
    compare(
        "bytecode",
        declared.bytecode.mode.as_str().to_owned(),
        recorded.bytecode.mode.as_str().to_owned(),
    );

    let mut found = Differences(found);

    found.compare_named(
        "group",
        &declared.groups,
        &recorded.groups,
        |group| &group.name,
        describe_group,
        group_differences,
    );
    found.compare_named(
        "mount",
        &declared.mounts,
        &recorded.mounts,
        |mount| &mount.name,
        describe_mount,
        mount_settings_differences,
    );
    found.compare_scaling(
        (&declared.scaling, declared.processes),
        (&recorded.scaling, recorded.processes),
    );

    // Tables too long to give, which are named (issue 1480).

    found.compare(
        "client_classes",
        &declared.client_classes,
        &recorded.client_classes,
        |_| String::new(),
    );
    found.compare(
        "request_filters",
        &declared.request_filters,
        &recorded.request_filters,
        |_| String::new(),
    );
    found.compare("logging", &declared.logging, &recorded.logging, |_| {
        String::new()
    });
    found.compare("secrets", &declared.secrets, &recorded.secrets, |_| {
        String::new()
    });

    if found.0.is_empty() && declared != recorded {
        found.0 = differing_fields(declared, recorded);
    }

    found.0
}

/// Error pages as one phrase: each key and what it is.
fn describe_error_pages(pages: &BTreeMap<String, muru_config::ErrorPage>) -> String {
    if pages.is_empty() {
        return "none".to_owned();
    }

    pages
        .iter()
        .map(
            |(key, page)| match (&page.file, &page.template, &page.path) {
                (Some(file), _, _) => format!("{key} file {file}"),
                (_, Some(_), _) => format!("{key} template"),
                (_, _, Some(path)) => format!("{key} path {path}"),
                _ => key.clone(),
            },
        )
        .collect::<Vec<_>>()
        .join(", ")
}

/// An error override as one phrase.
fn describe_error_override(table: Option<&muru_config::ErrorOverride>) -> String {
    match table {
        Some(table) => format!(
            "{} when {}",
            table
                .statuses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            table.when.as_deref().unwrap_or("all")
        ),
        None => "off".to_owned(),
    }
}

/// Maintenance exemptions as one phrase.
fn describe_maintenance(table: Option<&muru_config::Maintenance>) -> String {
    let Some(table) = table else {
        return "no exemptions".to_owned();
    };
    let mut parts = Vec::new();

    if !table.exempt_paths.is_empty() {
        parts.push(format!("paths {}", table.exempt_paths.join(", ")));
    }

    if !table.exempt_addresses.is_empty() {
        parts.push(format!("addresses {}", table.exempt_addresses.join(", ")));
    }

    if table.bypass_cookie.is_some() {
        parts.push("a bypass cookie".to_owned());
    }

    if let Some(retry) = &table.retry_after {
        parts.push(format!("retry after {retry}"));
    }

    if parts.is_empty() {
        "no exemptions".to_owned()
    } else {
        parts.join(", ")
    }
}

/// An environment as one phrase, for the report, never with a secret's
/// value.
fn describe_env(env: &[EnvSpec]) -> String {
    if env.is_empty() {
        return "none".to_owned();
    }

    env.iter()
        .map(EnvSpec::describe)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A memory policy as one phrase, for the report.
fn describe_memory(memory: &crate::model::MemoryPolicy) -> String {
    let size = |bytes: Option<u64>| {
        bytes
            .map(muru_config::format_size)
            .unwrap_or_else(|| "off".to_owned())
    };
    format!(
        "{} soft {} for {} (reclaim first {}), hard {}, every {}",
        memory.measure,
        size(memory.soft_limit),
        describe_ms(Some(memory.soft_for_ms)),
        memory.reclaim_first,
        size(memory.hard_limit),
        describe_ms(Some(memory.check_interval_ms)),
    )
}

/// A duration from a configuration table in milliseconds, none when the
/// key is absent.
fn parse_ms(text: Option<&String>, name: &str) -> Result<Option<u64>, String> {
    text.map(|text| {
        muru_config::parse_duration(text)
            .map(|duration| duration.as_millis() as u64)
            .map_err(|error| format!("{name}: {error}"))
    })
    .transpose()
}

/// A duration in milliseconds as the configuration writes it, or off.
fn describe_ms(ms: Option<u64>) -> String {
    match ms {
        Some(ms) => muru_config::format_duration(Duration::from_millis(ms)),
        None => "off".to_owned(),
    }
}

/// A GIL switch interval as the configuration writes it, or whose it is
/// when nothing sets one.
fn describe_switch_interval(us: Option<u64>) -> String {
    us.map_or_else(
        || "Python's own".to_owned(),
        muru_config::format_switch_interval,
    )
}

/// A group as one phrase, for the report.
fn describe_group(group: &GroupSpec) -> String {
    let mut on = match (group.paths.is_empty(), group.client_class.is_empty()) {
        (true, true) => "every path".to_owned(),
        (_, true) => group.paths.join(" "),
        (true, false) => format!("every path for {}", group.client_class.join(" ")),
        (false, false) => {
            format!(
                "{} for {}",
                group.paths.join(" "),
                group.client_class.join(" ")
            )
        }
    };

    if !group.host.is_empty() {
        on.push_str(&format!(" host {}", group.host.join(" ")));
    }

    if !group.method.is_empty() {
        on.push_str(&format!(" method {}", group.method.join(" ")));
    }

    if !group.mounts.is_empty() {
        on.push_str(&format!(" mounts {}", group.mounts.join(" ")));
    }

    let own = [
        ("soft_timeout", group.timeouts.soft_timeout_ms),
        ("hard_timeout", group.timeouts.hard_timeout_ms),
        ("hard_drain_grace", group.timeouts.hard_drain_grace_ms),
        ("loop_stall_timeout", group.timeouts.loop_stall_timeout_ms),
        ("gil_stall_timeout", group.timeouts.gil_stall_timeout_ms),
        ("start_timeout", group.timeouts.start_timeout_ms),
    ]
    .into_iter()
    .filter_map(|(name, ms)| ms.map(|ms| format!("{name} {}", describe_ms(Some(ms)))))
    .chain((!group.limits.is_empty()).then(|| group.limits.describe()))
    .collect::<Vec<_>>();

    format!(
        "{} {}x{} on {on}{}{}{}{}{}",
        group.name,
        group.processes,
        group.threads,
        match group.event_loop {
            muru_config::EventLoop::Asyncio => String::new(),
            other => format!(" loop {other}"),
        },
        if group.optional { " optional" } else { "" },
        if group.scaling.is_static() {
            String::new()
        } else {
            format!(" scaling {}", group.scaling.describe())
        },
        if own.is_empty() {
            String::new()
        } else {
            format!(" timeouts {}", own.join(", "))
        },
        group
            .memory
            .as_ref()
            .map(|memory| format!(" memory {}", describe_memory(memory)))
            .unwrap_or_default()
    )
}

/// The release's own directories as one phrase, for the report.
fn describe_static(entries: &[StaticSpec]) -> String {
    if entries.is_empty() {
        return "none".to_owned();
    }

    entries
        .iter()
        .map(|entry| format!("{} from {}", entry.path, entry.table().dir))
        .collect::<Vec<_>>()
        .join("; ")
}

/// A mount as one phrase, for the report.
fn describe_mount(mount: &MountSpec) -> String {
    let mut flags = Vec::new();

    if mount.internal {
        flags.push("internal".to_owned());
    }

    if !mount.accept_redirects_from.is_empty() {
        flags.push(format!(
            "redirects from {}",
            mount.accept_redirects_from.join(", ")
        ));
    }

    if mount.accel_redirect {
        flags.push("accel_redirect".to_owned());
    }

    if mount.cgi_local_redirect {
        flags.push("cgi_local_redirect".to_owned());
    }

    if !mount.sendfile_roots.is_empty() {
        flags.push(format!("sendfile from {}", mount.sendfile_roots.join(", ")));
    }

    if let Some(threads) = mount.threads {
        flags.push(format!("threads {}", threads.describe()));
    }

    if let Some(handoff) = mount.handoff {
        flags.push(format!("handoff {handoff}"));
    }

    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" ({})", flags.join(", "))
    };
    format!(
        "{} {} at {}{flags}",
        mount.name, mount.entrypoint, mount.path
    )
}

/// Generated ids in numeric order (r2 before r10), then any other id.
pub(crate) fn release_order(id: &str) -> (u8, u64, String) {
    match id
        .strip_prefix('r')
        .and_then(|rest| rest.parse::<u64>().ok())
    {
        Some(number) => (0, number, String::new()),
        None => (1, 0, id.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two specs that differ in one place, as their stored form has it:
    /// `at` in the first of `table`, or in the spec itself.
    fn changed(
        spec: &ReleaseSpec,
        table: Option<&str>,
        at: &str,
        value: serde_json::Value,
    ) -> ReleaseSpec {
        let mut stored = serde_json::to_value(spec).unwrap();

        match table {
            Some(table) => stored[table][0][at] = value,
            None => stored[at] = value,
        }

        let changed = serde_json::from_value(stored).unwrap();
        assert_ne!(&changed, spec, "{at} is not changed");
        changed
    }

    /// Issue 1480: whichever setting of a worker group, a mount or the
    /// release itself differs, the refusal names it and only it.
    #[test]
    fn a_refused_release_names_each_setting_that_differs() {
        let mut spec = crate::store::tests::spec();
        spec.groups = vec![
            serde_json::from_value(serde_json::json!({
                "name": "hot", "paths": ["/hot"], "processes": 1, "threads": 5,
                "sync_threads": 4, "concurrency": 100,
            }))
            .unwrap(),
        ];
        spec.mounts = vec![
            serde_json::from_value(serde_json::json!({
                "name": "api", "path": "/api", "entrypoint": "api:app", "interface": "wsgi",
            }))
            .unwrap(),
        ];
        assert_eq!(differences(&spec, &spec), Vec::<String>::new());

        let scaling = |key: &str, value: serde_json::Value| {
            let mut scaling = serde_json::to_value(&spec.groups[0].scaling).unwrap();
            scaling[key] = value;
            scaling
        };
        let memory = serde_json::json!({"hard_limit": 1 << 30});

        for (at, value, said) in [
            (
                "paths",
                serde_json::json!(["/a", "/b"]),
                "paths /a /b, recorded /hot",
            ),
            (
                "mounts",
                serde_json::json!(["api"]),
                "mounts api, recorded every mount",
            ),
            (
                "client_class",
                serde_json::json!(["bots"]),
                "client_class bots, recorded every class",
            ),
            (
                "host",
                serde_json::json!(["a.example"]),
                "host a.example, recorded every host",
            ),
            (
                "method",
                serde_json::json!(["POST"]),
                "method POST, recorded every method",
            ),
            (
                "optional",
                serde_json::json!(true),
                "optional true, recorded false",
            ),
            ("processes", serde_json::json!(2), "processes 2, recorded 1"),
            ("threads", serde_json::json!(6), "threads 6, recorded 5"),
            (
                "sync_threads",
                serde_json::json!(5),
                "sync_threads 5, recorded 4",
            ),
            (
                "event_loop",
                serde_json::json!("uvloop"),
                "loop uvloop, recorded asyncio",
            ),
            (
                "concurrency",
                serde_json::json!(200),
                "concurrency 200, recorded 100",
            ),
            (
                "scaling",
                scaling("scale_in_window_ms", serde_json::json!(1234)),
                "scaling",
            ),
            (
                "timeouts",
                serde_json::json!({"soft_timeout_ms": 5000}),
                "soft_timeout 5s, recorded the release's",
            ),
            (
                "timeouts",
                serde_json::json!({"hard_timeout_ms": 5000}),
                "hard_timeout 5s, recorded the release's",
            ),
            (
                "timeouts",
                serde_json::json!({"hard_drain_grace_ms": 5000}),
                "hard_drain_grace 5s, recorded the release's",
            ),
            (
                "timeouts",
                serde_json::json!({"loop_stall_timeout_ms": 5000}),
                "loop_stall_timeout 5s, recorded the release's",
            ),
            (
                "timeouts",
                serde_json::json!({"gil_stall_timeout_ms": 5000}),
                "gil_stall_timeout 5s, recorded the release's",
            ),
            (
                "timeouts",
                serde_json::json!({"start_timeout_ms": 5000}),
                "start_timeout 5s, recorded the release's",
            ),
            (
                "limits",
                serde_json::json!({"queue_timeout_ms": 5000}),
                "limits queue_timeout 5s, recorded the release's",
            ),
            (
                "memory",
                memory,
                "memory uss soft off for 120s (reclaim first true), hard 1GB, every 5s, \
                 recorded the release's",
            ),
            (
                "switch_interval_us",
                serde_json::json!(500),
                "switch_interval 0.5ms, recorded the release's",
            ),
            (
                "max_requests",
                serde_json::json!(9),
                "max_requests 9, recorded the release's",
            ),
            (
                "max_lifetime_ms",
                serde_json::json!(5000),
                "max_lifetime 5s, recorded the release's",
            ),
            (
                "max_surge",
                serde_json::json!(2),
                "max_surge 2, recorded the release's",
            ),
            (
                "max_unavailable",
                serde_json::json!(1),
                "max_unavailable 1, recorded the release's",
            ),
            (
                "initial_processes",
                serde_json::json!(1),
                "initial_processes 1, recorded not set",
            ),
        ] {
            let declared = changed(&spec, Some("groups"), at, value);
            assert_eq!(
                differences(&declared, &spec),
                [format!("group hot: {said}")]
            );
        }

        for (at, value, said) in [
            ("path", serde_json::json!("/v2"), "path /v2, recorded /api"),
            (
                "entrypoint",
                serde_json::json!("api:new"),
                "entrypoint api:new, recorded api:app",
            ),
            (
                "interface",
                serde_json::json!("asgi"),
                "interface asgi, recorded wsgi",
            ),
            (
                "internal",
                serde_json::json!(true),
                "internal true, recorded false",
            ),
            (
                "accept_redirects_from",
                serde_json::json!(["web"]),
                "accept_redirects_from web, recorded none",
            ),
            (
                "accel_redirect",
                serde_json::json!(true),
                "accel_redirect true, recorded false",
            ),
            (
                "cgi_local_redirect",
                serde_json::json!(true),
                "cgi_local_redirect true, recorded false",
            ),
            (
                "concurrency",
                serde_json::json!(7),
                "concurrency 7, recorded the default",
            ),
            (
                "max_connections",
                serde_json::json!(7),
                "max_connections 7, recorded the default",
            ),
            (
                "sendfile_roots",
                serde_json::json!(["/srv"]),
                "sendfile_roots /srv, recorded none",
            ),
            (
                "sendfile_header",
                serde_json::json!("X-Sendfile"),
                "sendfile_header X-Sendfile, recorded none",
            ),
            (
                "threads",
                serde_json::json!(4),
                "threads 4, recorded the shared pool",
            ),
            (
                "handoff",
                serde_json::json!("asgi"),
                "handoff asgi, recorded none",
            ),
        ] {
            let declared = changed(&spec, Some("mounts"), at, value);
            assert_eq!(
                differences(&declared, &spec),
                [format!("mount api: {said}")]
            );
        }

        // Those of the release that no phrase gives are named.

        for (at, value) in [
            (
                "scaling",
                scaling("reap_interval_ms", serde_json::json!(1234)),
            ),
            ("logging", serde_json::json!({"level": "DEBUG"})),
            ("stored", serde_json::json!("sha256:1234")),
            ("initial_processes", serde_json::json!(1)),
        ] {
            let declared = changed(&spec, None, at, value);
            assert_eq!(differences(&declared, &spec), [at]);
        }

        // The bounds of a fixed count follow it, and are not said twice.

        let mut declared = spec.clone();
        declared.groups[0].processes = 3;
        declared.groups[0].scaling.max_workers = 3;
        assert_eq!(
            differences(&declared, &spec),
            ["group hot: processes 3, recorded 1"]
        );

        // A group or a mount that only one of them has is given whole.

        let mut without = spec.clone();
        without.groups.clear();
        without.mounts.clear();
        assert_eq!(
            differences(&spec, &without),
            [
                "group hot 1x5 on /hot, recorded none",
                "mount api api:app at /api, recorded none"
            ]
        );
        assert_eq!(
            differences(&without, &spec),
            [
                "group hot none, recorded hot 1x5 on /hot",
                "mount api none, recorded api api:app at /api"
            ]
        );
    }

    #[test]
    fn a_static_routes_plan_line_names_its_directory_and_fallback() {
        let route = |keys: &str| -> muru_config::Route {
            toml::from_str(&format!("host = 'site'\npath = '/files'\n{keys}")).unwrap()
        };

        assert_eq!(
            describe_static_route("/srv/site", &route("static = '/srv/site'")),
            "static /srv/site"
        );
        assert_eq!(
            describe_static_route(
                "/srv/site",
                &route("static = '/srv/site'\nfallback = { app = 'shop' }")
            ),
            "static /srv/site, else shop"
        );
        assert_eq!(
            describe_static_route(
                "/srv/site",
                &route("static = '/srv/site'\nfallback = { upstream = 'legacy' }")
            ),
            "static /srv/site, else upstream legacy"
        );
        assert_eq!(
            route_target(&route("upstream = 'legacy'")),
            "upstream legacy"
        );
    }
    use crate::model::ReleaseState;

    fn store_with_shop(source: &Path) -> Store {
        let store = Store::in_memory().unwrap();
        store.ensure_app("shop").unwrap();
        let spec = resolve_spec(
            &pb::DeployRequest {
                app: "shop".to_owned(),
                source: source.display().to_string(),
                entrypoint: "shop.wsgi:application".to_owned(),
                python: "/usr/bin/python3".to_owned(),
                ..Default::default()
            },
            &Tables::default(),
            &crate::provision::Provisioning::off(),
        )
        .unwrap();
        store.create_release("shop", "r1", &spec).unwrap();
        store
            .set_release_state("shop", "r1", ReleaseState::Ready, "")
            .unwrap();
        store.set_app_releases("shop", Some("r1"), None).unwrap();

        store
    }

    fn source_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("muru-config-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // Issue 964: the count a release starts with, apart from the count
    // it is declared with.

    #[test]
    fn a_release_takes_an_initial_count_below_its_processes_for_each_group() {
        let source = source_dir();
        let groups: BTreeMap<String, GroupTable> = [
            (
                "jobs".to_owned(),
                GroupTable {
                    paths: vec!["/jobs".to_owned()],
                    processes: Some(2),
                    ..GroupTable::default()
                },
            ),
            (
                "reports".to_owned(),
                GroupTable {
                    paths: vec!["/reports".to_owned()],
                    ..GroupTable::default()
                },
            ),
        ]
        .into();
        let resolve = |initial: Option<u32>, own: &[(&str, u32)]| {
            let request = pb::DeployRequest {
                app: "shop".to_owned(),
                source: source.display().to_string(),
                entrypoint: "shop.wsgi:application".to_owned(),
                python: "/usr/bin/python3".to_owned(),
                processes: Some(4),
                initial_processes: initial,
                group_initial_processes: own
                    .iter()
                    .map(|(name, count)| ((*name).to_owned(), *count))
                    .collect(),
                ..Default::default()
            };
            let tables = Tables {
                groups: Some(&groups),
                ..Tables::default()
            };
            resolve_spec(&request, &tables, &crate::provision::Provisioning::off())
        };
        let counts = |spec: &ReleaseSpec| {
            (
                spec.initial_processes,
                spec.group_initial("jobs"),
                spec.group_initial("reports"),
            )
        };

        // Without one, every group starts at the count it is declared
        // with, and the release's is every group's, no more than its own.

        let spec = resolve(None, &[]).unwrap();
        assert_eq!(counts(&spec), (None, None, None));
        assert_eq!((spec.processes, spec.starting_processes()), (4, 4));

        let spec = resolve(Some(1), &[]).unwrap();
        assert_eq!(counts(&spec), (Some(1), Some(1), Some(1)));
        assert_eq!((spec.processes, spec.starting_processes()), (4, 1));
        assert_eq!(spec.group_initial("default"), Some(1));
        assert_eq!(spec.groups[0].starting_processes(), 1);

        let spec = resolve(Some(3), &[]).unwrap();
        assert_eq!(counts(&spec), (Some(3), None, Some(3)));

        // A group's own stands over the release's, and the count a
        // group is declared with is no initial count.

        let spec = resolve(Some(2), &[("reports", 1), ("jobs", 2)]).unwrap();
        assert_eq!(counts(&spec), (Some(2), None, Some(1)));
        assert_eq!(resolve(Some(4), &[]).unwrap().initial_processes, None);

        // One over the declared count, none at all and a group the
        // release does not have are refused.

        for (initial, own, expected) in [
            (
                Some(5),
                vec![],
                "5 initial processes are more than the 4 the release is declared with",
            ),
            (
                None,
                vec![("jobs", 3)],
                "more than the 2 the worker group jobs is declared with",
            ),
            (Some(0), vec![], "initial processes must be at least 1"),
            (
                None,
                vec![("nosuch", 1)],
                "the worker group nosuch, which the release does not have",
            ),
        ] {
            let refused = resolve(initial, &own).unwrap_err();
            assert!(refused.contains(expected), "{refused}");
        }
    }

    // Issue 1130: the start timeout is the release's, else 120 s, and a
    // group's own over it; the release's workers are waited for as long
    // as the longest of its required groups'.

    #[test]
    fn a_release_and_each_group_take_a_start_timeout() {
        let source = source_dir();
        let group = |text: &str| toml::from_str::<GroupTable>(text).unwrap();
        let groups: BTreeMap<String, GroupTable> = [
            (
                "reports".to_owned(),
                group("paths = ['/reports']\ntimeouts = { start_timeout = '10m' }\n"),
            ),
            (
                "batch".to_owned(),
                group(
                    "paths = ['/batch']\noptional = true\n\
                     timeouts = { start_timeout = '1h' }\n",
                ),
            ),
            ("plain".to_owned(), group("paths = ['/plain']\n")),
        ]
        .into();
        let resolve = |start: Option<u64>, groups: Option<&BTreeMap<String, GroupTable>>| {
            let request = pb::DeployRequest {
                app: "shop".to_owned(),
                source: source.display().to_string(),
                entrypoint: "shop.wsgi:application".to_owned(),
                python: "/usr/bin/python3".to_owned(),
                start_timeout_ms: start,
                ..Default::default()
            };
            let tables = Tables {
                groups,
                ..Tables::default()
            };
            resolve_spec(&request, &tables, &crate::provision::Provisioning::off())
        };

        let spec = resolve(None, None).unwrap();
        assert_eq!(spec.timeouts.start_timeout_ms, 120_000);
        assert_eq!(spec.load_timeout(), Duration::from_secs(120));
        assert_eq!(spec.ready_timeout(), Duration::from_secs(120));

        // Each group's own stands over the release's, and an optional
        // group's is not waited for.

        let spec = resolve(Some(30_000), Some(&groups)).unwrap();
        let resolved = |name: &str| {
            let group = spec.groups.iter().find(|group| group.name == name).unwrap();
            group.timeouts.resolve(&spec.timeouts).start_timeout_ms
        };
        assert_eq!(
            (resolved("reports"), resolved("batch"), resolved("plain")),
            (600_000, 3_600_000, 30_000)
        );
        assert_eq!(spec.load_timeout(), Duration::from_secs(30));
        assert_eq!(spec.ready_timeout(), Duration::from_secs(600));

        // Under a second is refused, for the release or a group.

        let refused = resolve(Some(500), None).unwrap_err();
        assert!(
            refused.contains("start_timeout must be at least 1s"),
            "{refused}"
        );

        let short: BTreeMap<String, GroupTable> = [(
            "reports".to_owned(),
            group("paths = ['/reports']\ntimeouts = { start_timeout = '0s' }\n"),
        )]
        .into();
        let refused = resolve(None, Some(&short)).unwrap_err();
        assert!(
            refused.contains("worker group reports: start_timeout must be at least 1s"),
            "{refused}"
        );
    }

    #[test]
    fn a_release_takes_its_swap_settings_from_the_request_and_refuses_both_zero() {
        let source = source_dir();
        let request = |max_surge, max_unavailable| pb::DeployRequest {
            app: "shop".to_owned(),
            source: source.display().to_string(),
            entrypoint: "shop.wsgi:application".to_owned(),
            python: "/usr/bin/python3".to_owned(),
            max_surge,
            max_unavailable,
            ..Default::default()
        };
        let resolve = |max_surge, max_unavailable| {
            resolve_spec(
                &request(max_surge, max_unavailable),
                &Tables::default(),
                &crate::provision::Provisioning::off(),
            )
        };

        // Section 7.8: the defaults are one over and none under.

        let plain = resolve(None, None).unwrap();
        assert_eq!(plain.swap(), (1, 0));
        assert_eq!(plain.group_swap("default"), (1, 0));

        let drain_first = resolve(Some(0), Some(1)).unwrap();
        assert_eq!(drain_first.swap(), (0, 1));

        // With both 0 no worker could be swapped, whichever way it is
        // said.

        for (max_surge, max_unavailable) in [(Some(0), None), (Some(0), Some(0))] {
            let error = resolve(max_surge, max_unavailable).unwrap_err();
            assert!(
                error.starts_with("max_surge and max_unavailable are both 0"),
                "{error}"
            );
        }
    }

    #[test]
    fn release_metadata_is_exported_applied_back_and_immutable() {
        let source = source_dir();
        let store = Store::in_memory().unwrap();
        store.ensure_app("shop").unwrap();
        let spec = resolve_spec(
            &pb::DeployRequest {
                app: "shop".to_owned(),
                source: source.display().to_string(),
                entrypoint: "shop.wsgi:application".to_owned(),
                python: "/usr/bin/python3".to_owned(),
                metadata: [
                    ("commit", "4f2a9c1e0b3d"),
                    ("ref", "refs/heads/main"),
                    ("description", ""),
                ]
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
                ..Default::default()
            },
            &Tables::default(),
            &crate::provision::Provisioning::off(),
        )
        .unwrap();

        // Issue 866: an empty value is left out, and the rest is kept.

        assert_eq!(spec.metadata.len(), 2);
        assert_eq!(
            crate::model::created_from(&spec),
            format!("{}, commit 4f2a9c1e0b3d of main", spec.source.display())
        );
        store.create_release("shop", "r1", &spec).unwrap();
        store
            .set_release_state("shop", "r1", ReleaseState::Ready, "")
            .unwrap();
        store.set_app_releases("shop", Some("r1"), None).unwrap();

        // The export writes it and applies back without a change; a file
        // that gives the release other metadata is refused.

        let text = export(&store, None).unwrap().to_toml().unwrap();
        assert!(text.contains("commit = \"4f2a9c1e0b3d\""), "{text}");
        let back = plan_with(&store, &Document::parse(&text).unwrap(), false, false);
        assert!(
            back.errors.is_empty() && back.changes.is_empty(),
            "{back:?}"
        );

        let changed = text.replace("4f2a9c1e0b3d", "9b01c33d7a2e");
        let refused = plan_with(&store, &Document::parse(&changed).unwrap(), false, false);
        assert!(
            refused.errors[0].contains("already exists with different settings (metadata"),
            "{:?}",
            refused.errors
        );

        // Metadata past its limits refuses the deploy.

        let bad = resolve_spec(
            &pb::DeployRequest {
                app: "shop".to_owned(),
                source: source.display().to_string(),
                entrypoint: "shop.wsgi:application".to_owned(),
                python: "/usr/bin/python3".to_owned(),
                metadata: [("url".to_owned(), "ftp://example.com".to_owned())].into(),
                ..Default::default()
            },
            &Tables::default(),
            &crate::provision::Provisioning::off(),
        );
        assert!(bad.unwrap_err().contains("http or https"));
    }

    #[test]
    fn an_export_applies_back_without_changes() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let document = export(&store, None).unwrap();
        let text = document.to_toml().unwrap();
        assert!(text.contains("[app.shop.release.r1]"), "{text}");

        let plan = plan(
            &store,
            &Document::parse(&text).unwrap(),
            true,
            false,
            &Defined::default(),
            &crate::provision::Provisioning::off(),
        );
        assert!(plan.errors.is_empty(), "{:?}", plan.errors);
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        assert_eq!(plan.unchanged, 1);
    }

    #[test]
    fn an_applications_access_log_choice_is_planned_stored_and_exported() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let mut document = export(&store, None).unwrap();
        let app = document.app.get_mut("shop").unwrap();
        app.access_log = Some(vec!["errors".to_owned(), "slow:250ms".to_owned()].into());
        app.access_log_exclude = vec!["path:/healthz".to_owned()];
        let planned = |document: &Document| {
            plan(
                &store,
                document,
                true,
                false,
                &Defined::default(),
                &crate::provision::Provisioning::off(),
            )
        };

        let first = planned(&document);
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        let [change] = &first.changes[..] else {
            panic!("one change: {:?}", first.changes);
        };
        assert_eq!(change.action.name(), "set-access-log");
        assert_eq!(
            change.action.phase(),
            Phase::Commit,
            "the edge needs a snapshot"
        );
        assert_eq!(
            change.detail,
            "access log errors, slow:250ms, leaving out path:/healthz"
        );

        // Stored, it is exported as written and applies back unchanged.

        let Action::SetAppAccessLog { access_log, .. } = &change.action else {
            panic!("{:?}", change.action);
        };
        store.set_app_access_log("shop", access_log).unwrap();
        assert_eq!(export(&store, None).unwrap(), document);
        assert!(planned(&document).changes.is_empty());

        let app = document.app.get_mut("shop").unwrap();
        app.access_log = Some(vec!["errors".to_owned(), "none".to_owned()].into());
        assert_eq!(
            planned(&document).errors,
            ["shop: access_log: none goes alone in a list"]
        );
    }

    #[test]
    fn a_release_records_the_layer_each_setting_came_from() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let document = export(&store, None).unwrap();
        let lines = release_layers(&store, &document).unwrap();
        let line = |key: &str| {
            lines
                .iter()
                .find(|line| line.starts_with(&format!("shop@r1: {key} = ")))
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(
            line("entrypoint"),
            "shop@r1: entrypoint = shop.wsgi:application (deploy flags)"
        );
        assert_eq!(line("threads"), "shop@r1: threads = 4 (default)");
        assert_eq!(
            line("timeouts.soft_timeout"),
            "shop@r1: timeouts.soft_timeout = off (default)"
        );

        // A deploy takes nothing from the release before it (issue 861):
        // what its flags and the source do not give is the default, and
        // with no entrypoint anywhere it is refused. A declared release
        // names its table.

        let request = pb::DeployRequest {
            app: "shop".to_owned(),
            source: source.display().to_string(),
            threads: Some(2),
            ..Default::default()
        };
        let off = crate::provision::Provisioning::off();
        let error = resolve_spec(&request, &Tables::default(), &off).unwrap_err();
        assert!(error.contains("has no entrypoint"), "{error}");

        let request = pb::DeployRequest {
            entrypoint: "shop.wsgi:application".to_owned(),
            ..request
        };
        let next = resolve_spec(&request, &Tables::default(), &off).unwrap();
        assert_eq!(next.layers.0["entrypoint"], "deploy flags");
        assert_eq!(next.layers.0["threads"], "deploy flags");
        assert_eq!(next.layers.0["sync_threads"], "default");

        let declared = Tables {
            declared: true,
            ..Tables::default()
        };
        let spec = resolve_spec(&request, &declared, &off).unwrap();
        assert_eq!(spec.layers.0["threads"], "the release table");
        assert_eq!(spec, next, "layers are not settings");
    }

    #[test]
    fn the_applications_settings_are_a_layer_an_export_writes_and_applies_back() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let settings = crate::app_settings::AppSettings::from_message(&pb::AppSettings {
            threads: Some(3),
            env: vec![pb::EnvEntry {
                name: "DATABASE_URL".to_owned(),
                value: "postgres://db/shop".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        store.set_app_settings("shop", &settings).unwrap();

        // A deploy that does not give them takes them, under its own
        // flags, and records where they came from.

        let request = pb::DeployRequest {
            app: "shop".to_owned(),
            source: source.display().to_string(),
            entrypoint: "shop.wsgi:application".to_owned(),
            processes: Some(2),
            ..Default::default()
        };
        let off = crate::provision::Provisioning::off();
        let spec =
            crate::app_settings::resolve(&request, &settings, &Tables::default(), &off).unwrap();
        assert_eq!((spec.processes, spec.threads), (2, 3));
        assert_eq!(spec.layers.0["threads"], "the application");
        assert_eq!(spec.layers.0["env.DATABASE_URL"], "the application");
        assert_eq!(spec.layers.0["processes"], "deploy flags");

        // The export writes them on the application's table, and applying
        // it back changes nothing; a document without them removes them.

        let planned =
            |document: &Document| plan(&store, document, true, false, &Defined::default(), &off);
        let text = export(&store, None).unwrap().to_toml().unwrap();
        let document = Document::parse(&text).unwrap();
        assert_eq!(document.app["shop"].threads, Some(3), "{text}");
        assert!(
            document.app["shop"].env.contains_key("DATABASE_URL"),
            "{text}"
        );
        assert!(planned(&document).changes.is_empty());

        let mut without = document.clone();
        let app = without.app.get_mut("shop").unwrap();
        app.threads = None;
        app.env.clear();
        let changes = planned(&without).changes;
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].action.name(), "set-settings");

        // The plan names what it takes away (ADR 0082), which muructl app
        // set may have given.

        assert_eq!(
            changes[0].detail,
            "no settings of its own; removes threads, env.DATABASE_URL"
        );

        let mut zero = document;
        zero.app.get_mut("shop").unwrap().processes = Some(0);
        assert_eq!(
            planned(&zero).errors,
            ["shop: processes must be more than 0"]
        );
    }

    #[test]
    fn a_directory_in_the_source_is_recorded_by_its_place() {
        // Issue 900: source:SUBDIR and a relative path name one directory
        // of the release's own source, kept relative to it, written back
        // as source:SUBDIR, and checked to be there.

        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join("assets")).unwrap();
        std::fs::create_dir_all(source.path().join("downloads")).unwrap();

        let entry = |dir: &str| muru_config::StaticDir {
            path: "/assets/".to_owned(),
            dir: dir.to_owned(),
            ..Default::default()
        };

        for dir in ["assets", "./assets/", "source:assets"] {
            let spec = static_spec(&entry(dir), source.path()).unwrap();
            assert_eq!(spec.within, Some(crate::model::Within::Source), "{dir}");
            assert_eq!(spec.dir, Path::new("assets"), "{dir}");
            assert_eq!(spec.table().dir, "source:assets", "{dir}");
            assert_eq!(
                spec.directory(Path::new("/srv/r2"), &crate::places::Places::default()),
                Some(PathBuf::from("/srv/r2/assets"))
            );
        }

        let whole = static_spec(&entry("source:"), source.path()).unwrap();
        assert_eq!(whole.table().dir, "source:");

        let error = static_spec(&entry("source:gone"), source.path()).unwrap_err();
        assert!(error.contains("is not a directory"), "{error}");

        // Issue 1030: an absolute directory is a place's binding to give,
        // and a named place is kept by its name.

        let absolute = source.path().join("assets").display().to_string();
        let error = static_spec(&entry(&absolute), source.path()).unwrap_err();
        assert!(
            error.contains("is an absolute path; declare a place"),
            "{error}"
        );

        let spec = static_spec(&entry("datasets:public"), source.path()).unwrap();
        assert_eq!(
            spec.within,
            Some(crate::model::Within::Place("datasets".to_owned()))
        );
        assert_eq!(spec.table().dir, "datasets:public");
        assert_eq!(root_by_place("datasets:public"), "datasets:public");

        // File hint roots in the source are kept as source:SUBDIR too.

        assert_eq!(root_by_place("downloads"), "source:downloads");
        assert_eq!(root_by_place("source:./downloads"), "source:downloads");
        assert_eq!(root_by_place("media:"), "media:");
        assert_eq!(root_by_place("/srv/files"), "/srv/files");

        // Issue 1027: a path that leaves the source is never rewritten
        // as one in it, so the check that follows refuses what was given.

        assert_eq!(root_by_place("../downloads"), "../downloads");
        let error = static_spec(&entry("../assets"), source.path()).unwrap_err();
        assert!(
            error.contains("\"../assets\" leaves the release's source ("),
            "{error}"
        );
    }

    #[test]
    fn an_application_without_a_serving_release_still_exports() {
        let source = source_dir();
        let store = store_with_shop(&source);
        store.set_app_releases("shop", None, Some("r1")).unwrap();

        let text = export(&store, None).unwrap().to_toml().unwrap();
        let back = Document::parse(&text).unwrap();
        assert!(back.app.contains_key("shop"), "{text}");
        assert!(back.app["shop"].release.is_empty(), "{text}");
    }

    #[test]
    fn a_new_release_is_deployed_and_a_changed_one_refused() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let text = format!(
            "[app.shop.release.r1]\nsource = '{0}'\nentrypoint = 'shop.wsgi:application'\npython = '/usr/bin/python3'\nthreads = 2\n\
             [app.shop.release.r2]\nsource = '{0}'\nentrypoint = 'shop.wsgi:application'\npython = '/usr/bin/python3'\n\
             [app.blog.release.r1]\nsource = '{0}'\nentrypoint = 'blog:app'\npython = '/usr/bin/python3'\n\
             [host.blog]\nnames = ['blog.test']\n",
            source.display()
        );

        let plan = plan(
            &store,
            &Document::parse(&text).unwrap(),
            false,
            false,
            &Defined::default(),
            &crate::provision::Provisioning::off(),
        );
        assert_eq!(plan.errors.len(), 1, "{:?}", plan.errors);
        assert!(
            plan.errors[0].contains("shop@r1 already exists")
                && plan.errors[0].contains("threads 2, recorded 4"),
            "{}",
            plan.errors[0]
        );
        let names: Vec<(&str, String)> = plan
            .changes
            .iter()
            .map(|change| (change.action.name(), change.subject()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("create-app", "blog".to_owned()),
                ("deploy", "blog@r1".to_owned()),
                ("deploy", "shop@r2".to_owned()),
                ("create-host", "host blog".to_owned()),
            ]
        );
    }

    #[test]
    fn a_release_tables_instrumentation_and_preload_modules_replace_the_sources() {
        let source = std::env::temp_dir().join(format!(
            "muru-config-instrumentation-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("pyproject.toml"),
            "[tool.muru]\nentrypoint = 'shop.wsgi:application'\n\
             preload_modules = ['shop.reports']\n\
             [[tool.muru.instrumentation]]\nmodule = 'importtimer'\n\
             settings = { output = 'times.json' }\n",
        )
        .unwrap();
        let resolve = |keys: &str| {
            let text = format!(
                "[app.shop.release.r1]\nsource = '{}'\npython = '/usr/bin/python3'\n{keys}",
                source.display()
            );
            let document = Document::parse(&text).unwrap();
            resolve_declared(
                "shop",
                &document.app["shop"].release["r1"],
                &crate::app_settings::AppSettings::default(),
                &source.display().to_string(),
                &crate::provision::Provisioning::off(),
            )
        };
        let modules = |spec: &ReleaseSpec| {
            spec.instrumentation
                .iter()
                .map(|entry| entry.module.clone())
                .collect::<Vec<_>>()
        };

        // The source's list, with its settings, unless the table gives one.

        let spec = resolve("").unwrap();
        assert_eq!(modules(&spec), ["importtimer"]);
        assert_eq!(spec.instrumentation[0].settings["output"], "times.json");

        let spec = resolve("[[app.shop.release.r1.instrumentation]]\nmodule = 'apm'\n").unwrap();
        assert_eq!(modules(&spec), ["apm"]);
        assert_eq!(table_from(&spec).instrumentation.unwrap()[0].module, "apm");

        // Issue 739: preload_modules is a list as well, the source's
        // unless the table gives one, and checked.

        assert_eq!(resolve("").unwrap().preload_modules, ["shop.reports"]);
        let spec = resolve("preload_modules = ['openpyxl']\n").unwrap();
        assert_eq!(spec.preload_modules, ["openpyxl"]);
        assert_eq!(table_from(&spec).preload_modules.unwrap(), ["openpyxl"]);
        assert_eq!(
            resolve("preload_modules = ['shop/reports']\n").unwrap_err(),
            "preload_modules: \"shop/reports\" is not a dotted Python module name"
        );

        // Issue 740: lazy_imports from the table, its module at the head
        // of the list the host is given and kept out of the release's own
        // list, which may not name it.

        assert!(!resolve("").unwrap().lazy_imports);
        let spec = resolve("lazy_imports = true\n").unwrap();
        let given: Vec<String> = spec
            .host_instrumentation()
            .into_iter()
            .map(|entry| entry.module)
            .collect();
        assert_eq!(given, [muru_config::LAZY_IMPORTS_MODULE, "importtimer"]);
        assert_eq!(modules(&spec), ["importtimer"]);
        assert_eq!(table_from(&spec).lazy_imports, Some(true));
        let by_hand = "[[app.shop.release.r1.instrumentation]]\nmodule = 'muru._lazy_imports'\n";
        assert!(
            resolve(by_hand)
                .unwrap_err()
                .contains("set up by the lazy_imports and import_report keys")
        );

        // A module named twice is refused.

        let twice = "[[app.shop.release.r1.instrumentation]]\nmodule = 'apm'\n\
                     [[app.shop.release.r1.instrumentation]]\nmodule = 'apm'\n";
        assert_eq!(
            resolve(twice).unwrap_err(),
            "instrumentation module apm is listed twice"
        );
    }

    #[test]
    fn the_sources_tracing_puts_its_module_first_and_an_export_keeps_it() {
        let source =
            std::env::temp_dir().join(format!("muru-config-tracing-{}", std::process::id()));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("pyproject.toml"),
            "[tool.muru]\nentrypoint = 'shop.wsgi:application'\ntracing = true\n\
             [[tool.muru.instrumentation]]\nmodule = 'importtimer'\n\
             [tool.muru.mounts.raw]\npath = '/raw'\nentrypoint = 'raw:app'\n\
             tracing_middleware = true\n",
        )
        .unwrap();
        let resolve = |keys: &str| {
            let text = format!(
                "[app.shop.release.r1]\nsource = '{}'\npython = '/usr/bin/python3'\n{keys}",
                source.display()
            );
            let document = Document::parse(&text).unwrap();
            resolve_declared(
                "shop",
                &document.app["shop"].release["r1"],
                &crate::app_settings::AppSettings::default(),
                &source.display().to_string(),
                &crate::provision::Provisioning::off(),
            )
        };

        let spec = resolve("").unwrap();
        let modules: Vec<&str> = spec
            .instrumentation
            .iter()
            .map(|entry| entry.module.as_str())
            .collect();

        assert_eq!(modules, [muru_config::TRACING_MODULE, "importtimer"]);
        assert_eq!(
            spec.instrumentation[0].settings["middleware"],
            serde_json::json!({"entrypoint": false, "mounts": ["raw"]})
        );

        // The exported list carries the entry, and declaring it again
        // keeps it rather than adding a second.

        let exported = table_from(&spec).instrumentation.unwrap();
        let declared =
            toml::to_string(&serde_json::json!({ "instrumentation": exported })).unwrap();
        let declared = declared.replace(
            "[[instrumentation]]",
            "[[app.shop.release.r1.instrumentation]]",
        );
        let declared = declared.replace(
            "[instrumentation.settings",
            "[app.shop.release.r1.instrumentation.settings",
        );

        let again = resolve(&declared).unwrap();
        assert_eq!(again.instrumentation, spec.instrumentation);
    }

    #[test]
    fn a_release_tables_handoff_and_build_keys_come_before_the_sources() {
        let source =
            std::env::temp_dir().join(format!("muru-config-handoff-build-{}", std::process::id()));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("pyproject.toml"),
            "[tool.muru]\nentrypoint = 'shop.wsgi:application'\nhandoff = 'asgi'\n\
             [tool.muru.build]\nsource_builds = true\ncompile_bytecode = false\n",
        )
        .unwrap();
        let release = |keys: &str| {
            format!(
                "[app.shop.release.r1]\nsource = '{}'\npython = '/usr/bin/python3'\n{keys}",
                source.display()
            )
        };
        let resolve = |text: &str| {
            let document = Document::parse(text).unwrap();
            let table = &document.app["shop"].release["r1"];
            resolve_declared(
                "shop",
                table,
                &crate::app_settings::AppSettings::default(),
                &source.display().to_string(),
                &crate::provision::Provisioning::off(),
            )
            .unwrap()
        };

        // The table's keys are the release's, whatever the source says.

        let declared = release(
            "handoff = 'wsgi'\n[app.shop.release.r1.build]\nsource_builds = false\ncompile_bytecode = true\n",
        );
        let spec = resolve(&declared);
        assert_eq!(spec.handoff, Some(muru_config::Handoff::Wsgi));
        assert!(!spec.build.source_builds);
        assert!(spec.build.compile_bytecode);

        // A table that leaves them out takes the source's.

        let spec = resolve(&release(""));
        assert_eq!(spec.handoff, Some(muru_config::Handoff::Asgi));
        assert!(spec.build.source_builds);
        assert!(!spec.build.compile_bytecode);

        // Recorded from the table, the same table is unchanged, and one
        // that says otherwise is refused, naming each key that differs.

        let store = Store::in_memory().unwrap();
        store.ensure_app("shop").unwrap();
        store
            .create_release("shop", "r1", &resolve(&declared))
            .unwrap();
        let planned = |text: &str| {
            plan(
                &store,
                &Document::parse(text).unwrap(),
                false,
                false,
                &Defined::default(),
                &crate::provision::Provisioning::off(),
            )
        };

        let same = planned(&declared);
        assert!(same.errors.is_empty(), "{:?}", same.errors);
        assert!(same.changes.is_empty(), "{:?}", same.changes);
        assert_eq!(same.unchanged, 1);

        // An export writes the build keys the release was made with, so
        // the exported file applies with nothing to change (issue 1208).

        store.set_app_releases("shop", Some("r1"), None).unwrap();
        let exported = export(&store, Some("shop")).unwrap();
        let build = exported.app["shop"].release["r1"].build.as_ref().unwrap();
        assert_eq!(build.source_builds, Some(false));
        assert_eq!(build.compile_bytecode, Some(true));

        let again = plan(
            &store,
            &exported,
            false,
            false,
            &Defined::default(),
            &crate::provision::Provisioning::off(),
        );
        assert!(again.errors.is_empty(), "{:?}", again.errors);
        assert!(again.changes.is_empty(), "{:?}", again.changes);

        let changed = planned(&release(""));
        assert_eq!(changed.errors.len(), 1, "{:?}", changed.errors);

        for difference in [
            "handoff asgi, recorded wsgi",
            "build.source_builds true, recorded false",
            "build.compile_bytecode false, recorded true",
        ] {
            assert!(
                changed.errors[0].contains(difference),
                "{}",
                changed.errors[0]
            );
        }

        std::fs::remove_dir_all(&source).unwrap();
    }

    /// Shop with r1 serving, as `store_with_shop` leaves it, and r2
    /// recorded beside it, ready and not serving.
    fn store_with_two(source: &Path) -> Store {
        let store = store_with_shop(source);
        let spec = store.release("shop", "r1").unwrap().spec;
        store.create_release("shop", "r2", &spec).unwrap();
        store
            .set_release_state("shop", "r2", ReleaseState::Ready, "")
            .unwrap();
        store
    }

    /// A document declaring shop's releases with these ids, as the store
    /// records them, under an application table with these keys.
    fn shop_releases(source: &Path, ids: &[&str], keys: &str) -> Document {
        let mut text = format!("[app.shop]\n{keys}\n");

        for id in ids {
            text.push_str(&format!(
                "[app.shop.release.{id}]\nsource = '{}'\nentrypoint = 'shop.wsgi:application'\n\
                 python = '/usr/bin/python3'\n",
                source.display()
            ));
        }

        Document::parse(&text).unwrap()
    }

    fn plan_with(store: &Store, document: &Document, prune: bool, hold: bool) -> Plan {
        plan(
            store,
            document,
            prune,
            hold,
            &Defined::default(),
            &crate::provision::Provisioning::off(),
        )
    }

    /// Each change's action and subject, with what becomes of a release
    /// a deploy adds: serving, held or stopped.
    fn steps(plan: &Plan) -> Vec<(&'static str, String, &'static str)> {
        plan.changes
            .iter()
            .map(|change| {
                let added = match change.action {
                    Action::Deploy { added, .. } => added.as_str(),
                    _ => "",
                };

                (change.action.name(), change.subject(), added)
            })
            .collect()
    }

    #[test]
    fn serving_holds_or_stops_the_other_releases_an_apply_adds() {
        let source = source_dir();
        let store = store_with_shop(&source);

        // Issue #449: r2 declared beside r1, with r1 still serving and no
        // route naming it, is recorded and left stopped.

        let staged = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2"], "serving = 'r1'"),
            false,
            false,
        );
        assert!(staged.errors.is_empty(), "{:?}", staged.errors);
        assert_eq!(
            steps(&staged),
            vec![("deploy", "shop@r2".to_owned(), "stopped")]
        );
        assert!(
            staged.changes[0].detail.starts_with("stopped: "),
            "{}",
            staged.changes[0].detail
        );
        assert_eq!(staged.unchanged, 1);

        // Issue #420: a split in the same files that gives it 0% starts it
        // held, to serve its share and previews.

        let mut split = shop_releases(&source, &["r1", "r2"], "serving = 'r1'");
        let routed = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n[[route]]\nhost = 'shop'\napp = 'shop'\n\
             path = '/'\ntraffic = { split = { r1 = 100, r2 = 0 } }\n",
        )
        .unwrap();
        split.merge(routed).unwrap();
        let held = plan_with(&store, &split, false, false);
        assert!(held.errors.is_empty(), "{:?}", held.errors);
        let deploys: Vec<_> = steps(&held)
            .into_iter()
            .filter(|(action, _, _)| *action == "deploy")
            .collect();
        assert_eq!(deploys, vec![("deploy", "shop@r2".to_owned(), "held")]);

        // So does an overlay in the same files that pins it, which needs
        // it ready to activate.

        let mut pinned = shop_releases(&source, &["r1", "r2"], "serving = 'r1'");
        let overlaid = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n[[route]]\nname = 'root'\nhost = 'shop'\n\
             app = 'shop'\npath = '/'\n[overlay.cutover]\nroutes.root.traffic = { pin = 'r2' }\n\
             preconditions = { release_ready = 'r2' }\n",
        )
        .unwrap();
        pinned.merge(overlaid).unwrap();
        let held = plan_with(&store, &pinned, false, false);
        assert!(held.errors.is_empty(), "{:?}", held.errors);
        let deploys: Vec<_> = steps(&held)
            .into_iter()
            .filter(|(action, _, _)| *action == "deploy")
            .collect();
        assert_eq!(deploys, vec![("deploy", "shop@r2".to_owned(), "held")]);

        // Without the key the one release an apply adds serves, and an
        // apply that adds several is refused (issue 926): the order of
        // ids no longer picks one. --hold starts every one held.

        let one = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2"], ""),
            false,
            false,
        );
        assert_eq!(
            steps(&one),
            vec![("deploy", "shop@r2".to_owned(), "serving")]
        );
        assert!(one.changes[0].detail.starts_with("serving: "));

        let document = shop_releases(&source, &["r1", "r3", "r2"], "");
        let several = plan_with(&store, &document, false, false);
        assert_eq!(
            several.errors,
            [
                "shop: the files add 2 releases (r2, r3) and do not say which serves; name one \
                 with the application's serving key, or hold them all with --hold"
            ]
        );
        let all_held = plan_with(&store, &document, false, true);
        assert!(
            steps(&all_held)
                .iter()
                .all(|(_, _, added)| *added == "held"),
            "{:?}",
            steps(&all_held)
        );

        // Naming a release the apply adds deploys it to serve, whatever
        // the order.

        let named = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2", "r3"], "serving = 'r2'"),
            false,
            false,
        );
        assert_eq!(
            steps(&named),
            vec![
                ("deploy", "shop@r2".to_owned(), "serving"),
                ("deploy", "shop@r3".to_owned(), "stopped"),
            ]
        );
    }

    #[test]
    fn serving_a_release_the_daemon_has_promotes_it_after_the_routes() {
        let source = source_dir();
        let store = store_with_two(&source);
        let mut document = shop_releases(&source, &["r1", "r2"], "serving = 'r2'");
        let routed = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n[[route]]\nhost = 'shop'\napp = 'shop'\npath = '/'\n",
        )
        .unwrap();
        document.merge(routed).unwrap();

        let promoted = plan_with(&store, &document, false, false);
        assert!(promoted.errors.is_empty(), "{:?}", promoted.errors);
        assert_eq!(
            steps(&promoted),
            vec![
                ("create-host", "host shop".to_owned(), ""),
                ("create-route", "route shop /".to_owned(), ""),
                ("promote", "shop@r2".to_owned(), ""),
            ]
        );
        assert_eq!(promoted.changes[2].detail, "serving in place of shop@r1");
        assert_eq!(promoted.changes[2].action.phase(), Phase::Commit);
        assert_eq!(promoted.changes[2].action.serves(), Some(("shop", "r2")));

        // A release the daemon has need not be declared without --prune;
        // naming the one that serves changes nothing.

        let undeclared = plan_with(
            &store,
            &shop_releases(&source, &["r1"], "serving = 'r2'"),
            false,
            false,
        );
        assert_eq!(
            steps(&undeclared),
            vec![("promote", "shop@r2".to_owned(), "")]
        );
        let same = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2"], "serving = 'r1'"),
            false,
            false,
        );
        assert!(
            same.errors.is_empty() && same.changes.is_empty(),
            "{same:?}"
        );

        // --hold leaves traffic where it is, which a promotion does not.

        let held = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2"], "serving = 'r2'"),
            false,
            true,
        );
        assert_eq!(held.errors.len(), 1, "{:?}", held.errors);
        assert!(
            held.errors[0].contains("--hold leaves traffic where it is"),
            "{}",
            held.errors[0]
        );
    }

    #[test]
    fn the_commit_phase_writes_the_routes_and_the_serving_release_together() {
        let source = source_dir();
        let store = store_with_two(&source);
        let mut document = shop_releases(&source, &["r1", "r2"], "serving = 'r2'");
        let routed = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n[[route]]\nhost = 'shop'\napp = 'shop'\npath = '/'\n",
        )
        .unwrap();
        document.merge(routed).unwrap();
        let plan = plan_with(&store, &document, false, false);

        let committed = commit(&store, &plan.changes).unwrap();
        assert_eq!(
            committed.outcomes,
            vec![
                Some("created".to_owned()),
                Some("created".to_owned()),
                Some("serving".to_owned()),
            ]
        );
        assert_eq!(
            committed.promoted,
            vec![("shop".to_owned(), "r2".to_owned(), Some("r1".to_owned()))]
        );
        let app = store.app("shop").unwrap();
        assert_eq!(
            (app.current.as_deref(), app.previous.as_deref()),
            (Some("r2"), Some("r1"))
        );
        assert_eq!(store.hosts().unwrap().len(), 1);
        assert_eq!(store.routes().unwrap().len(), 1);

        // A write that fails leaves out every other: here an access log
        // for an application the store does not have, after a host.

        let store = store_with_two(&source);
        let mut changes = plan.changes.clone();
        changes.push(Change {
            action: Action::SetAppAccessLog {
                app: "gone".to_owned(),
                access_log: crate::model::AccessLogSpec::default(),
            },
            detail: String::new(),
        });

        let refused = commit(&store, &changes).unwrap_err();
        assert!(refused.contains("gone"), "{refused}");
        assert!(store.hosts().unwrap().is_empty());
        assert!(store.routes().unwrap().is_empty());
        assert_eq!(store.app("shop").unwrap().current.as_deref(), Some("r1"));
    }

    #[test]
    fn an_apply_adds_releases_before_it_commits_and_removes_them_last() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let mut document = shop_releases(&source, &["r1", "r2"], "");
        let routed = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n[[route]]\nhost = 'shop'\napp = 'shop'\npath = '/'\n",
        )
        .unwrap();
        document.merge(routed).unwrap();
        let plan = plan_with(&store, &document, false, false);
        let phases: Vec<(&str, Phase)> = plan
            .changes
            .iter()
            .map(|change| (change.action.name(), change.action.phase()))
            .collect();
        assert!(plan.errors.is_empty(), "{:?}", plan.errors);
        assert!(
            phases.contains(&("deploy", Phase::Prepare))
                && phases.contains(&("create-host", Phase::Commit))
                && phases.contains(&("create-route", Phase::Commit)),
            "{phases:?}"
        );
        let serving: Vec<_> = plan
            .changes
            .iter()
            .filter_map(|change| change.action.serves())
            .collect();
        assert_eq!(serving, vec![("shop", "r2")]);

        let pruned = plan_with(&store, &Document::default(), true, false);
        assert!(
            pruned
                .changes
                .iter()
                .all(|change| change.action.phase() == Phase::Finish),
            "{:?}",
            pruned.changes
        );
    }

    #[test]
    fn serving_must_name_a_declared_release_or_one_the_daemon_has() {
        let source = source_dir();
        let store = store_with_shop(&source);

        let refused = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2"], "serving = 'r9'"),
            false,
            false,
        );
        assert_eq!(
            refused.errors,
            vec!["shop: serving names r9, which is neither declared nor a release the daemon has"]
        );
    }

    /// A rollout of shop's candidate against r1, in this state.
    fn shop_rollout(
        id: &str,
        candidate: &str,
        state: crate::model::RolloutState,
        message: &str,
    ) -> crate::model::Rollout {
        crate::model::Rollout {
            app: "shop".to_owned(),
            id: id.to_owned(),
            candidate: candidate.to_owned(),
            baseline: "r1".to_owned(),
            steps: Vec::new(),
            gates: crate::model::RolloutGates {
                max_error_rate: 0.01,
                max_p95_ms: None,
                max_p99_ms: None,
                max_worker_faults: 0,
                max_queue_wait_p95_ms: None,
                probes: Vec::new(),
                min_requests: 10,
            },
            approve_each_step: false,
            state,
            step: 0,
            step_started_unix_ms: 0,
            message: message.to_owned(),
            created_unix_ms: id.parse().unwrap_or(0),
            updated_unix_ms: 0,
            shared: None,
        }
    }

    #[test]
    fn serving_does_not_promote_a_rolled_back_candidate() {
        let source = source_dir();
        let store = store_with_two(&source);
        let document = shop_releases(&source, &["r1", "r2"], "serving = 'r2'");
        let rolled_back = crate::model::RolloutState::RolledBack;
        store
            .put_rollout(&shop_rollout(
                "1",
                "r2",
                rolled_back,
                "gate failed at 10%: errors",
            ))
            .unwrap();

        // Issue #448: r2's rollout rolled back, so the files refuse to
        // promote it.

        let refused = plan_with(&store, &document, false, false);
        assert_eq!(
            refused.errors,
            vec![
                "shop: serving names r2, whose rollout rolled back (gate failed at 10%: errors); \
                 name another release, or promote it by hand with `muructl rollout bluegreen \
                 shop@r2`"
            ]
        );

        // A later rollout of r2 that promoted it is its latest, and
        // another release's rollback says nothing of r2.

        let promoted = crate::model::RolloutState::Promoted;
        store
            .put_rollout(&shop_rollout("2", "r2", promoted, ""))
            .unwrap();
        store
            .put_rollout(&shop_rollout(
                "3",
                "r3",
                rolled_back,
                "aborted by hand at 50%",
            ))
            .unwrap();
        let allowed = plan_with(&store, &document, false, false);
        assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
        assert_eq!(steps(&allowed), vec![("promote", "shop@r2".to_owned(), "")]);
    }

    #[test]
    fn a_rollout_under_way_leaves_serving_to_its_baseline_or_candidate() {
        let source = source_dir();
        let store = store_with_two(&source);
        store
            .put_rollout(&shop_rollout(
                "1",
                "r2",
                crate::model::RolloutState::Running,
                "",
            ))
            .unwrap();

        // The candidate: the rollout moves traffic to it, and a release
        // the apply adds is left stopped.

        let candidate = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2", "r3"], "serving = 'r2'"),
            false,
            false,
        );
        assert!(
            candidate.errors.is_empty() && candidate.warnings.is_empty(),
            "{candidate:?}"
        );
        assert_eq!(
            steps(&candidate),
            vec![("deploy", "shop@r3".to_owned(), "stopped")]
        );

        // The baseline: nothing changes now, with a warning that the
        // files would undo the rollout once it promotes.

        let baseline = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2"], "serving = 'r1'"),
            false,
            false,
        );
        assert!(
            baseline.errors.is_empty() && baseline.changes.is_empty(),
            "{baseline:?}"
        );
        assert_eq!(baseline.warnings.len(), 1, "{:?}", baseline.warnings);
        assert!(
            baseline.warnings[0].contains("promotes r1 back"),
            "{}",
            baseline.warnings[0]
        );

        // Any other release is refused.

        let other = plan_with(
            &store,
            &shop_releases(&source, &["r1", "r2", "r3"], "serving = 'r3'"),
            false,
            false,
        );
        assert_eq!(other.errors.len(), 1, "{:?}", other.errors);
        assert!(
            other.errors[0].contains("a rollout of shop@r2 is under way")
                && other.errors[0].contains("muructl rollout abort shop"),
            "{}",
            other.errors[0]
        );
    }

    #[test]
    fn prune_needs_the_release_that_serves_declared() {
        let source = source_dir();
        let store = store_with_two(&source);

        // r1 serves, by the key or as the release that serves now, and
        // the files leave it out.

        for keys in ["serving = 'r1'", ""] {
            let document = shop_releases(&source, &["r2"], keys);
            let refused = plan_with(&store, &document, true, false);
            assert_eq!(refused.errors.len(), 1, "{keys}: {:?}", refused.errors);
            assert!(
                refused.errors[0].starts_with("shop@r1 serves and the files do not declare it"),
                "{}",
                refused.errors[0]
            );
            assert!(plan_with(&store, &document, false, false).errors.is_empty());
        }

        // Naming the declared release promotes it, and r1, which the
        // promotion makes the release a rollback restores, stays for a
        // later prune (ADR 0082), where it was removed with its rollback.

        let moved = plan_with(
            &store,
            &shop_releases(&source, &["r2"], "serving = 'r2'"),
            true,
            false,
        );
        assert!(moved.errors.is_empty(), "{:?}", moved.errors);
        assert_eq!(steps(&moved), vec![("promote", "shop@r2".to_owned(), "")]);
        assert!(
            moved.warnings.iter().any(|warning| warning
                == "shop@r1 is not declared and stays for now: it serves, or a rollback restores \
                    it, and a later --prune removes it once neither holds"),
            "{:?}",
            moved.warnings
        );
    }

    #[test]
    fn an_apply_does_not_undo_a_rollback_and_says_when_it_reverts_a_command() {
        // ADR 0082. r2 serves by an apply; a rollback by command takes it
        // out of traffic, and the files still name it.

        let source = source_dir();
        let store = store_with_two(&source);
        store
            .set_app_releases("shop", Some("r2"), Some("r1"))
            .unwrap();
        store
            .set_serving_origin("shop", crate::model::ServingSetBy::Apply)
            .unwrap();
        let names_r2 = shop_releases(&source, &["r1", "r2"], "serving = 'r2'");
        assert!(
            plan_with(&store, &names_r2, false, false)
                .changes
                .is_empty()
        );

        store
            .set_app_releases("shop", Some("r1"), Some("r2"))
            .unwrap();
        store
            .set_serving_origin(
                "shop",
                crate::model::ServingSetBy::Rollback {
                    from: "r2".to_owned(),
                },
            )
            .unwrap();
        let refused = plan_with(&store, &names_r2, false, false);
        assert_eq!(refused.errors.len(), 1, "{:?}", refused.errors);
        assert!(
            refused.errors[0].starts_with(
                "shop: serving names r2, which muructl rollback took out of traffic at "
            ),
            "{}",
            refused.errors[0]
        );
        assert!(
            refused.errors[0].ends_with(
                "name another release with serving, or promote it again with muructl rollout \
                 bluegreen shop@r2"
            ),
            "{}",
            refused.errors[0]
        );

        // The files naming the release that serves now agree with the
        // rollback, and plan nothing.

        let names_r1 = shop_releases(&source, &["r1", "r2"], "serving = 'r1'");
        let agreed = plan_with(&store, &names_r1, false, false);
        assert!(
            agreed.errors.is_empty() && agreed.changes.is_empty(),
            "{agreed:?}"
        );

        // Promoted again by command, r2 serves with no origin recorded,
        // and the files that name it agree. Files that name r1 then move
        // traffic back, and say that a command had chosen r2.

        store
            .set_app_releases("shop", Some("r2"), Some("r1"))
            .unwrap();
        assert!(
            plan_with(&store, &names_r2, false, false)
                .changes
                .is_empty()
        );

        let reverted = plan_with(&store, &names_r1, false, false);
        assert_eq!(
            steps(&reverted),
            vec![("promote", "shop@r1".to_owned(), "")]
        );
        assert_eq!(
            reverted.warnings,
            [
                "shop@r2 was made serving by a command, not by applied files; this apply moves \
                 the application's traffic to shop@r1"
            ]
        );
    }

    #[test]
    fn an_export_names_the_release_that_serves() {
        let source = source_dir();
        let store = store_with_two(&source);
        store
            .set_app_releases("shop", Some("r2"), Some("r1"))
            .unwrap();

        let serving = export(&store, None).unwrap();
        assert_eq!(serving.app["shop"].serving.as_deref(), Some("r2"));
        assert_eq!(
            serving.app["shop"].release.keys().collect::<Vec<_>>(),
            ["r2"]
        );
        let text = serving.to_toml().unwrap();
        assert!(text.contains("serving = \"r2\""), "{text}");

        // Applied back it changes nothing, and r1, which no route names,
        // is left out; applied to a node without them, r2 serves.

        let exported = Document::parse(&text).unwrap();
        let back = plan_with(&store, &exported, false, false);
        assert!(
            back.errors.is_empty() && back.changes.is_empty(),
            "{back:?}"
        );
        assert_eq!(back.unchanged, 1);
        let elsewhere = plan_with(&Store::in_memory().unwrap(), &exported, false, false);
        assert_eq!(
            steps(&elsewhere),
            vec![
                ("create-app", "shop".to_owned(), ""),
                ("deploy", "shop@r2".to_owned(), "serving"),
            ]
        );
    }

    #[test]
    fn prune_keeps_what_a_kept_route_names() {
        let source = source_dir();
        let store = store_with_two(&source);
        store.ensure_app("blog").unwrap();
        let routes = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n\
             [[route]]\nhost = 'shop'\napp = 'shop'\npath = '/'\n\
             traffic = { split = { r1 = 100, r2 = 0 } }\n",
        )
        .unwrap();
        let with = |ids: &[&str], extra: &str| {
            let mut document = shop_releases(&source, ids, "serving = 'r1'");
            document.merge(routes.clone()).unwrap();
            document.merge(Document::parse(extra).unwrap()).unwrap();
            document
        };

        // Issue #442: the kept route's split names r2, which the files
        // leave out.

        let refused = plan_with(&store, &with(&["r1"], ""), true, false);
        assert_eq!(
            refused.errors,
            vec![
                "route shop /: names release shop@r2, which the files do not declare, so --prune \
                 would remove it; declare it, or take the name out"
            ]
        );
        assert!(
            plan_with(&store, &with(&["r1"], ""), false, false)
                .errors
                .is_empty()
        );
        let declared = plan_with(&store, &with(&["r1", "r2"], ""), true, false);
        assert!(declared.errors.is_empty(), "{:?}", declared.errors);

        // A kept route to an application the files leave out is refused
        // as well.

        let blog = "[[route]]\nhost = 'shop'\napp = 'blog'\npath = '/blog'\n";
        let orphaned = plan_with(&store, &with(&["r1", "r2"], blog), true, false);
        assert_eq!(orphaned.errors.len(), 1, "{:?}", orphaned.errors);
        assert!(
            orphaned.errors[0].starts_with("route shop /blog: names app blog"),
            "{}",
            orphaned.errors[0]
        );

        // The export writes the releases its routes name, so it prunes
        // back without a change.

        store.put_host("shop", &routes.host["shop"]).unwrap();
        store.put_route(&routes.route[0]).unwrap();
        store.delete_app("blog").unwrap();
        let exported = export(&store, None).unwrap();
        let back = plan_with(&store, &exported, true, false);
        assert!(
            back.errors.is_empty() && back.changes.is_empty(),
            "{back:?}"
        );
    }

    #[test]
    fn an_export_of_one_application_writes_a_static_route_falling_back_to_it() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let routed = Document::parse(
            "[host.site]\nnames = ['shop.test']\n\n\
             [[route]]\nhost = 'site'\npath = '/'\nstatic = '/srv/site'\n\
             fallback = { app = 'shop' }\n",
        )
        .unwrap();
        store.put_host("site", &routed.host["site"]).unwrap();
        store.put_route(&routed.route[0]).unwrap();

        // The static route reaches shop through its fallback (issue 918),
        // so it comes with its host; an export of another application
        // writes neither.

        let exported = export(&store, Some("shop")).unwrap();
        assert_eq!(exported.route, routed.route);
        assert!(exported.host.contains_key("site"));

        store.ensure_app("blog").unwrap();
        let other = export(&store, Some("blog")).unwrap();
        assert!(other.route.is_empty() && other.host.is_empty());
    }

    #[test]
    fn an_export_writes_the_releases_its_routes_traffic_names() {
        let source = source_dir();
        let store = store_with_two(&source);
        let spec = store.release("shop", "r1").unwrap().spec;
        store.create_release("shop", "r3", &spec).unwrap();
        let routed = Document::parse(
            "[host.shop]\nnames = ['shop.test']\n\
             [[route]]\nhost = 'shop'\napp = 'shop'\npath = '/'\n\
             traffic = { split = { r1 = 100, r2 = 0 } }\n\
             [[route]]\nhost = 'shop'\napp = 'shop'\npath = '/beta'\n\
             traffic = { classes = { beta = 'r3' } }\n",
        )
        .unwrap();
        store.put_host("shop", &routed.host["shop"]).unwrap();

        for route in &routed.route {
            store.put_route(route).unwrap();
        }

        // Issue #440: r1 serves, and r2 and r3 come along because the
        // routes name them.

        let exported = export(&store, None).unwrap();
        assert_eq!(exported.app["shop"].serving.as_deref(), Some("r1"));
        assert_eq!(
            exported.app["shop"].release.keys().collect::<Vec<_>>(),
            ["r1", "r2", "r3"]
        );

        // Applied to a node without them, r1 serves and the others are
        // held.

        let defined = Defined {
            client_classes: vec!["beta".to_owned()],
            ..Defined::default()
        };
        let elsewhere = plan(
            &Store::in_memory().unwrap(),
            &exported,
            false,
            false,
            &defined,
            &crate::provision::Provisioning::off(),
        );
        assert!(elsewhere.errors.is_empty(), "{:?}", elsewhere.errors);
        let deploys: Vec<_> = steps(&elsewhere)
            .into_iter()
            .filter(|(action, _, _)| *action == "deploy")
            .collect();
        assert_eq!(
            deploys,
            vec![
                ("deploy", "shop@r1".to_owned(), "serving"),
                ("deploy", "shop@r2".to_owned(), "held"),
                ("deploy", "shop@r3".to_owned(), "held"),
            ]
        );
    }

    #[test]
    fn a_release_that_asks_for_more_than_the_caps_the_plan_leaves_is_warned_of() {
        // Issue 1428: the caps are the stored ones with the plan's own
        // changes made, and only a release the plan adds is warned of.

        let source = tempfile::tempdir().unwrap();
        let store = Store::in_memory().unwrap();
        let planned = |text: &str, prune: bool| {
            let text = text.replace("SOURCE", &source.path().display().to_string());
            let planned = plan_with(&store, &Document::parse(&text).unwrap(), prune, false);
            assert_eq!(planned.errors, Vec::<String>::new());
            planned.warnings
        };
        let release = "[app.shop.release.r1]\nsource = 'SOURCE'\n\
                       entrypoint = 'shop.wsgi:application'\npython = '/usr/bin/python3'\n\
                       max_body_size = '80MB'\n";
        let host = |cap: &str| format!("[host.api]\nnames = ['api.test']\nlimits = {cap}\n");
        let route = "[[route]]\nhost = 'api'\napp = 'shop'\n";
        let asks = "shop@r1: the release asks for max_body_size 80MB; lowered to the cap of";

        assert_eq!(planned(release, false), Vec::<String>::new());
        assert_eq!(
            planned(&release.replace("80MB", "200MB"), false),
            [
                "shop@r1: the release asks for max_body_size 200MB; lowered to the cap of 100MB \
                 (the daemon's [limits])"
            ]
        );
        assert_eq!(
            planned(
                &format!("[app.shop.limits]\nmax_body_size = '20MB'\n{release}"),
                false
            ),
            [format!("{asks} 20MB (application shop's limits)")]
        );

        let small = host("{ max_body_size = '10MB' }");
        let by_host = [format!("{asks} 10MB (host api's limits)")];
        assert_eq!(
            planned(&format!("{small}{route}{release}"), false),
            by_host,
            "a host and a route of the same files"
        );

        // A stored host caps a release that only a stored route reaches,
        // until the files raise the cap or a prune removes them.

        let before = Document::parse(&format!("{small}{route}")).unwrap();
        store.put_host("api", &before.host["api"]).unwrap();
        store.put_route(&before.route[0]).unwrap();
        assert_eq!(planned(release, false), by_host);
        assert_eq!(planned(release, true), Vec::<String>::new());
        assert_eq!(
            planned(
                &format!("{}{release}", host("{ max_body_size = '90MB' }")),
                false
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_request_filter_is_applied_exported_and_pruned() {
        let store = Store::in_memory().unwrap();
        let file = Defined {
            filters: crate::filters::File::from_message(&pb::FileFilters {
                filters: vec!["name = 'probes'\npaths = ['/healthz']".to_owned()],
                ..Default::default()
            }),
            ..Defined::default()
        };
        let planned = |text: &str, prune: bool| {
            plan(
                &store,
                &Document::parse(text).unwrap(),
                prune,
                false,
                &file,
                &crate::provision::Provisioning::off(),
            )
        };

        // A filter and the host whose list names it, in one document.

        let text = "[[request_filter]]\nname = 'noise'\nany_of = ['probes', 'path:/static']\n\n\
                    [host.main]\nnames = ['shop.example.com']\naccess_log_exclude = ['noise']\n";
        let first = planned(text, false);
        assert_eq!((&first.errors, &first.warnings), (&vec![], &vec![]));
        assert_eq!(
            first
                .changes
                .iter()
                .find(|change| change.action.name() == "create-request-filter")
                .map(|change| change.detail.as_str()),
            Some("any_of = ['probes', 'path:/static']")
        );

        for change in &first.changes {
            match &change.action {
                Action::PutRequestFilter { filter, .. } => {
                    store.put_request_filter(filter).unwrap();
                }
                Action::PutHost { name, host, .. } => store.put_host(name, host).unwrap(),
                _ => {}
            }
        }

        assert!(planned(text, false).changes.is_empty());

        // What is exported is the same filter.

        let exported = export(&store, None).unwrap();
        assert_eq!(
            exported.request_filter,
            Document::parse(text).unwrap().request_filter
        );

        // Taken away, the host's list names nothing, which is a warning
        // and not a refusal.

        let pruned = planned(
            "[host.main]\nnames = ['shop.example.com']\naccess_log_exclude = ['noise']\n",
            true,
        );
        assert!(pruned.errors.is_empty(), "{:?}", pruned.errors);
        assert_eq!(pruned.warnings.len(), 1, "{:?}", pruned.warnings);
        assert!(
            pruned.warnings[0]
                .starts_with("[host.main] access_log_exclude names the request filter noise"),
            "{:?}",
            pruned.warnings
        );
        assert!(
            pruned
                .changes
                .iter()
                .any(|change| change.action.name() == "remove-request-filter")
        );

        // What is wrong in itself is refused, and so is a name that the
        // daemon's file has and a circle of names.

        for (text, expected) in [
            (
                "[[request_filter]]\nname = 'probes'\nstatus = 200\n",
                "request_filter probes: the daemon configuration file defines it",
            ),
            (
                "[[request_filter]]\nname = 'quiet'\nany_of = ['still']\n\
                 [[request_filter]]\nname = 'still'\nany_of = ['quiet']\n",
                "name each other in a circle",
            ),
        ] {
            let errors = planned(text, false).errors.join("\n");
            assert!(errors.contains(expected), "{expected}: {errors}");
        }
    }

    #[test]
    fn applied_classes_keep_their_place_and_limits_may_be_named() {
        let store = Store::in_memory().unwrap();
        let file = Defined {
            rate_limits: vec!["crawlers".to_owned()],
            client_classes: vec!["partner".to_owned()],
            ..Defined::default()
        };
        let class =
            |name: &str| format!("[[client_class]]\nname = '{name}'\nuser_agent = ['{name}']\n");
        let placed = |plan: &Plan| -> Vec<(String, i64)> {
            plan.changes
                .iter()
                .filter_map(|change| match &change.action {
                    Action::PutClientClass {
                        class, position, ..
                    } => Some((class.name.clone(), *position)),
                    _ => None,
                })
                .collect()
        };
        let record = |plan: &Plan| {
            for change in &plan.changes {
                if let Action::PutClientClass {
                    class, position, ..
                } = &change.action
                {
                    store.put_client_class(class, *position).unwrap();
                }
            }
        };

        // A host may draw from a limit the same document defines.

        let text = format!(
            "{}{}[rate_limit.slow]\nrate = '1/s'\n\
             [host.shop]\nnames = ['shop.example.com']\nrate_limits = ['slow']\n",
            class("late"),
            class("early")
        );
        let first = plan(
            &store,
            &Document::parse(&text).unwrap(),
            false,
            false,
            &file,
            &crate::provision::Provisioning::off(),
        );
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        assert_eq!(
            placed(&first),
            [("late".to_owned(), 0), ("early".to_owned(), 1)]
        );
        record(&first);

        let again = format!("{}{}", class("late"), class("early"));
        assert!(
            plan(
                &store,
                &Document::parse(&again).unwrap(),
                false,
                false,
                &file,
                &crate::provision::Provisioning::off(),
            )
            .changes
            .is_empty()
        );

        // A new class goes after those recorded; with prune the
        // document's order is the order.

        let added = plan(
            &store,
            &Document::parse(&class("extra")).unwrap(),
            false,
            false,
            &file,
            &crate::provision::Provisioning::off(),
        );
        assert_eq!(placed(&added), [("extra".to_owned(), 2)]);

        let reordered = format!("{}{}", class("early"), class("late"));
        let pruned = plan(
            &store,
            &Document::parse(&reordered).unwrap(),
            true,
            false,
            &file,
            &crate::provision::Provisioning::off(),
        );
        assert_eq!(
            placed(&pruned),
            [("early".to_owned(), 0), ("late".to_owned(), 1)]
        );

        let refused = format!(
            "{}[[client_class]]\nname = 'listed'\nuser_agent_list = 'bots.txt'\n\
             [rate_limit.crawlers]\nrate = '1/s'\n",
            class("partner")
        );
        let errors = plan(
            &store,
            &Document::parse(&refused).unwrap(),
            false,
            false,
            &file,
            &crate::provision::Provisioning::off(),
        )
        .errors
        .join("\n");

        for expected in [
            "client_class partner: the daemon configuration file defines it",
            "client_class listed: the list bots.txt must be an absolute path",
            "rate_limit crawlers: the daemon configuration file defines it",
        ] {
            assert!(errors.contains(expected), "{expected}: {errors}");
        }
    }

    #[test]
    fn routes_for_client_classes_share_a_path() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let defined = Defined {
            client_classes: vec!["partner".to_owned(), "ai-crawler".to_owned()],
            ..Defined::default()
        };
        let routes = |extra: &str| {
            format!(
                "[host.shop]\nnames = ['shop.example.com']\n\
                 [[route]]\nhost = 'shop'\napp = 'shop'\n\
                 [[route]]\nhost = 'shop'\napp = 'shop'\nmatch = {{ client_class = ['partner'] }}\n\
                 traffic = {{ classes = {{ ai-crawler = 'r1' }} }}\n{extra}"
            )
        };

        let plan = plan(
            &store,
            &Document::parse(&routes("")).unwrap(),
            false,
            false,
            &defined,
            &crate::provision::Provisioning::off(),
        );
        assert!(plan.errors.is_empty(), "{:?}", plan.errors);
        let subjects: Vec<String> = plan.changes.iter().map(Change::subject).collect();
        assert!(
            subjects.contains(&"route shop /".to_owned())
                && subjects.contains(&"route shop / client_class=partner".to_owned()),
            "{subjects:?}"
        );

        let text = routes(
            "[[route]]\nhost = 'shop'\napp = 'shop'\nmatch = { client_class = ['partner', 'bots'] }\n\
             traffic = { classes = { robots = 'r9' } }\n",
        );
        let refused = super::plan(
            &store,
            &Document::parse(&text).unwrap(),
            false,
            false,
            &defined,
            &crate::provision::Provisioning::off(),
        );
        let errors = refused.errors.join("\n");

        for expected in [
            "no client class named bots",
            "no client class named robots",
            "traffic names shop@r9, which does not exist",
            "another route with the path is for client class partner",
        ] {
            assert!(errors.contains(expected), "{expected}: {errors}");
        }
    }

    #[test]
    fn prune_removes_what_is_not_declared() {
        let source = source_dir();
        let store = store_with_shop(&source);
        let plan = plan(
            &store,
            &Document::default(),
            true,
            false,
            &Defined::default(),
            &crate::provision::Provisioning::off(),
        );
        let names: Vec<(&str, String)> = plan
            .changes
            .iter()
            .map(|change| (change.action.name(), change.subject()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("remove-release", "shop@r1".to_owned()),
                ("remove-app", "shop".to_owned()),
            ]
        );
        assert!(plan.errors.is_empty());
    }

    #[test]
    fn files_with_no_key_are_kept_apart_and_default_is_pruned_only_by_name() {
        use crate::deployments::{Kind, Prune, fold, stored};

        let store = Store::in_memory().unwrap();
        let class = |agents: &str| {
            format!("[[client_class]]\nname = 'ai-crawler'\nuser_agent = [{agents}]\n")
        };
        let plan_of = |files: &[(&str, &str)], prune: Prune| {
            let documents = files
                .iter()
                .map(|(text, path)| (Document::parse(text).unwrap(), (*path).to_owned()))
                .collect();
            let declared = fold(documents, &stored(&store)).unwrap();
            plan_declared(
                &store,
                &declared,
                prune,
                false,
                &Defined::default(),
                &crate::provision::Provisioning::off(),
            )
        };
        let record = |plan: &Plan| {
            assert!(plan.errors.is_empty(), "{:?}", plan.errors);
            commit(&store, &plan.changes).unwrap();
            store.set_owners(&plan.owners, &plan.files).unwrap();
        };

        // Two projects' files with no key, each with its application and
        // a class of the same name: the first is the deployment shop, and
        // the second, the deployment blog, may not change shop's class.

        let shop = format!("[app.shop]\n{}", class("'GPTBot'"));
        let blog = format!("[app.blog]\n{}", class("'GPTBot', 'ClaudeBot'"));
        let first = plan_of(&[(&shop, "/work/shop/muru.deploy.toml")], Prune::No);
        record(&first);
        assert_eq!(
            stored(&store).get(&(Kind::ClientClass, "ai-crawler".to_owned())),
            Some(&"shop".to_owned())
        );

        let second = plan_of(&[(&blog, "/work/blog/muru.deploy.toml")], Prune::Files);
        assert_eq!(
            second.errors,
            [
                "client_class ai-crawler belongs to the deployment shop, and an apply of the \
              deployment blog does not change it"
            ]
        );

        // A prune from blog's file reaches the deployment blog alone.

        let pruned = plan_of(
            &[("[app.blog]\n", "/work/blog/muru.deploy.toml")],
            Prune::Files,
        );
        record(&pruned);
        assert!(
            pruned
                .changes
                .iter()
                .all(|change| !change.action.name().starts_with("remove")),
            "{:?}",
            pruned.changes
        );

        // A file with no key and no application is default's. Another
        // file that changes what it declared is warned of, naming it.

        let hosts = "[host.main]\nnames = ['example.com']\n";
        record(&plan_of(&[(hosts, "/srv/site/hosts.toml")], Prune::No));
        assert_eq!(
            store
                .declared_files()
                .unwrap()
                .get(&(Kind::Host, "main".to_owned())),
            Some(&"/srv/site/hosts.toml".to_owned())
        );
        assert!(
            plan_of(&[(hosts, "/srv/site/hosts.toml")], Prune::No)
                .warnings
                .is_empty()
        );
        assert!(
            plan_of(&[(hosts, "/srv/other/hosts.toml")], Prune::No)
                .warnings
                .is_empty()
        );

        let other = "[host.main]\nnames = ['example.org']\n";
        let replaced = plan_of(&[(other, "/srv/other/hosts.toml")], Prune::No);
        assert_eq!(
            replaced.warnings,
            [
                "host main in the deployment default is replaced; the last apply that declared it \
              was of /srv/site/hosts.toml"
            ]
        );
        record(&replaced);
        assert!(
            plan_of(&[(other, "/srv/other/hosts.toml")], Prune::No)
                .warnings
                .is_empty()
        );

        // A prune that would take something from default is refused
        // unless it names default.

        let legacy = "[host.legacy]\nnames = ['legacy.example.com']\n";
        let refused = plan_of(&[(legacy, "/srv/site/legacy.toml")], Prune::Files);
        assert_eq!(
            refused.errors,
            [
                "--prune would remove from the deployment default: host main; give the file a \
              deployment key, or say --prune=default"
            ]
        );

        let asked = plan_of(&[(legacy, "/srv/site/legacy.toml")], Prune::Default);
        assert!(asked.errors.is_empty(), "{:?}", asked.errors);
        assert!(asked.changes.iter().any(|change| {
            change.action.name() == "remove-host" && change.subject() == "host main"
        }));
        assert!(
            asked
                .changes
                .iter()
                .all(|change| change.subject() != "shop"),
            "{:?}",
            asked.changes
        );
    }

    #[test]
    fn a_releases_services_are_checked_and_fixed_with_it() {
        let table = |text: &str| -> BTreeMap<String, muru_config::Service> {
            toml::from_str(text).unwrap()
        };
        let declared = table(
            "[worker]\ncommand = ['celery', 'worker']\ninstances = 2\nswitch = 'start-first'\n\
             [beat]\ncommand = ['celery', 'beat']\n",
        );
        assert_eq!(resolve_services(&declared).unwrap(), declared);
        assert_eq!(
            resolve_services(&table("[Worker]\ncommand = ['x']\n")).unwrap_err(),
            "services.Worker: \"Worker\" is not a valid name"
        );
        assert_eq!(
            resolve_services(&table("[worker]\ncommand = ['x']\nuser = 'root'\n")).unwrap_err(),
            "services.worker: user is not set on a project's service, which runs as its \
             application does"
        );
        assert!(
            resolve_services(&table("[worker]\ninstances = 2\n"))
                .unwrap_err()
                .starts_with("services.worker: command: ")
        );
    }

    #[test]
    fn a_node_refuses_the_services_its_daemon_is_set_not_to_run() {
        use muru_config::ServicesAccepted;

        let store = Store::in_memory().unwrap();
        let errors = |accepted: ServicesAccepted| {
            plan(
                &store,
                &Document::parse("[service.redis]\ncommand = ['redis-server']\n").unwrap(),
                false,
                false,
                &Defined {
                    services: accepted,
                    ..Defined::default()
                },
                &crate::provision::Provisioning::off(),
            )
            .errors
        };
        assert_eq!(errors(ServicesAccepted::All), Vec::<String>::new());
        assert_eq!(errors(ServicesAccepted::Node), Vec::<String>::new());
        assert_eq!(
            errors(ServicesAccepted::None),
            [
                "[service.redis]: this node runs no services: services = 'none' in the \
                 [daemon] table of the daemon's file"
            ]
        );

        // A release's services are refused by both, and one without
        // services by neither.

        let declared: BTreeMap<String, muru_config::Service> =
            toml::from_str("[worker]\ncommand = ['w']\n").unwrap();
        assert!(refuse_project_services(ServicesAccepted::All, &declared).is_ok());
        assert!(refuse_project_services(ServicesAccepted::None, &BTreeMap::new()).is_ok());
        assert_eq!(
            refuse_project_services(ServicesAccepted::Node, &declared).unwrap_err(),
            "it declares a service (worker), and this node runs no services of a project: \
             services = 'node' in the [daemon] table of the daemon's file"
        );
        assert!(refuse_project_services(ServicesAccepted::None, &declared).is_err());
    }

    #[test]
    fn services_are_applied_exported_changed_and_pruned() {
        let store = Store::in_memory().unwrap();
        let planned = |text: &str, prune: bool| {
            plan(
                &store,
                &Document::parse(text).unwrap(),
                prune,
                false,
                &Defined::default(),
                &crate::provision::Provisioning::off(),
            )
        };
        let lines = |plan: &Plan| -> Vec<String> {
            plan.changes
                .iter()
                .map(|change| {
                    format!(
                        "{} {}: {}",
                        change.action.name(),
                        change.subject(),
                        change.detail
                    )
                })
                .collect()
        };
        let declared = "[service.redis]\ncommand = ['redis-server']\n\
                        [service.tunnel]\ncommand = ['cloudflared', 'run']\ninstances = 2\n";

        // New services are created, with their commands as the detail.

        let first = planned(declared, false);
        assert_eq!(first.errors, Vec::<String>::new());
        assert_eq!(
            lines(&first),
            [
                "create-service service redis: redis-server",
                "create-service service tunnel: cloudflared run, 2 instances",
            ]
        );
        commit(&store, &first.changes).unwrap();
        let recorded = store.services().unwrap();
        assert_eq!(
            recorded
                .iter()
                .map(|stored| (stored.name.as_str(), stored.number, stored.held))
                .collect::<Vec<_>>(),
            [("redis", 1, false), ("tunnel", 2, false)]
        );

        // Applied again nothing changes, and the export applies back.

        assert!(planned(declared, false).changes.is_empty());
        let exported = export(&store, None).unwrap();
        assert_eq!(exported.service.len(), 2);
        assert!(
            planned(&exported.to_toml().unwrap(), true)
                .changes
                .is_empty()
        );

        // A change says what it does, and keeps the service's number
        // and whether it was stopped by hand.

        store.set_service_held("tunnel", true).unwrap();
        let changed = planned(
            "[service.tunnel]\ncommand = ['cloudflared', 'run', 'shop']\ninstances = 2\n",
            true,
        );
        assert_eq!(
            lines(&changed),
            [
                "update-service service tunnel: command changed; its 2 instances are restarted",
                "remove-service service redis: not declared; its instances are stopped",
            ]
        );
        commit(&store, &changed.changes).unwrap();
        let recorded = store.services().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!((recorded[0].number, recorded[0].held), (2, true));

        // A table that cannot be run is an error, and plans nothing.

        let refused = planned("[service.Bad]\ncommand = ['x']\n[service.empty]\n", false);
        assert_eq!(
            refused.errors,
            [
                "service \"Bad\" is not a valid name",
                "service empty: command: a service needs the command it runs",
            ]
        );
        assert!(refused.changes.is_empty());
    }

    #[test]
    fn validation_names_every_problem() {
        let store = Store::in_memory().unwrap();
        let text = "[app.Shop.release.r1]\nentrypoint = 'a:b'\n\
                    [app.shop.release.r1]\nentrypoint = 'a:b'\n\
                    [app.shop.release.r2]\nsource = '/nonexistent/dir'\n\
                    [[listener]]\naddress = '127.0.0.1:8080'\n";

        let plan = plan(
            &store,
            &Document::parse(text).unwrap(),
            false,
            false,
            &Defined::default(),
            &crate::provision::Provisioning::off(),
        );

        // A table of the daemon's own configuration is an error too
        // (issue 862), where it was a warning.

        assert_eq!(plan.errors.len(), 4, "{:?}", plan.errors);
        assert_eq!(
            plan.errors[0],
            "[[listener]] is part of the daemon's own configuration, which muructl apply does \
             not change: put it in the daemon's configuration file and run muructl daemon reload"
        );
        assert!(plan.errors[1].contains("\"Shop\" is not a valid application name"));
        assert!(plan.errors[2].contains("shop@r1 has no source directory"));
        assert!(plan.errors[3].contains("is not a directory"));
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        assert_eq!(plan.changes.len(), 1, "the app is still created");
    }

    #[test]
    fn an_overlay_that_takes_away_what_its_condition_reads_is_a_warning() {
        let document = Document::parse(
            r#"
[condition.crawler-surge]
when = "request_share{app='shop',client_class='ai-crawler'} > 0.3"
clear_when = "request_share{app='shop',client_class='ai-crawler'} < 0.1"

[condition.errors]
when = "error_rate{app='shop'} > 0.2"

[overlay.snapshot-crawlers]
routes.root.client_routes.ai-crawler = { target = { static = '/srv/snapshot' } }

[overlay.limit-crawlers]
routes.root.client_routes.ai-crawler = { rate_limits = ['crawlers'] }

[overlay.snapshot-all]
routes.root = { target = { static = '/srv/snapshot' } }

[overlay.snapshot-latched]
routes.root = { target = { static = '/srv/snapshot' } }
latch = true
"#,
        )
        .unwrap();
        let routes = BTreeMap::from([("root".to_owned(), "shop".to_owned())]);
        let warn = |overlay: &str, condition: &str| {
            starved(
                overlay,
                &document.overlay[overlay],
                condition,
                &document.condition[condition],
                &routes,
            )
        };

        // Issue 725: a class's route to a snapshot starves a term that
        // picks the class out, but not one over all the requests, and a
        // rate limit starves nothing.

        let snapshot = warn("snapshot-crawlers", "crawler-surge");
        assert_eq!(snapshot.len(), 1);
        assert!(
            snapshot[0].contains("takes shop's ai-crawler requests away"),
            "{snapshot:?}"
        );
        assert!(warn("snapshot-crawlers", "errors").is_empty());
        assert!(warn("limit-crawlers", "crawler-surge").is_empty());

        // The route's own target starves every term of the application.

        assert!(warn("snapshot-all", "errors")[0].contains("takes shop's traffic away"));
        assert_eq!(warn("snapshot-all", "crawler-surge").len(), 1);

        // Issue 729: a latched overlay is ended by hand.

        assert!(warn("snapshot-latched", "errors").is_empty());
    }

    #[test]
    fn generated_ids_sort_numerically() {
        let mut ids = vec!["r10", "r2", "blue", "r1"];
        ids.sort_by_key(|id| release_order(id));
        assert_eq!(ids, vec!["r1", "r2", "r10", "blue"]);
    }

    #[test]
    fn the_hard_timeout_must_back_the_soft_one_up() {
        let timeouts = |soft: Option<u64>, hard: Option<u64>| crate::model::WorkerTimeouts {
            soft_timeout_ms: soft,
            hard_timeout_ms: hard,
            ..Default::default()
        };
        assert_eq!(check_timeouts(&timeouts(None, None)), Ok(()));
        assert_eq!(check_timeouts(&timeouts(Some(30_000), None)), Ok(()));
        assert_eq!(
            check_timeouts(&timeouts(Some(30_000), Some(35_000))),
            Ok(())
        );
        assert_eq!(
            check_timeouts(&timeouts(Some(30_000), Some(34_999))),
            Err("hard_timeout must exceed soft_timeout by at least 5s".to_owned())
        );
        assert_eq!(
            check_timeouts(&timeouts(Some(0), None)),
            Err("soft_timeout must be longer than nothing".to_owned())
        );
    }

    #[test]
    fn scaling_tables_resolve_with_defaults_and_are_checked() {
        let (spec, processes) = resolve_scaling(None, 2, "scaling").unwrap();
        assert!(spec.is_static());
        assert_eq!((spec.max_workers, processes), (2, 2));

        let table = muru_config::Scaling {
            mode: Some(ScalingMode::Spare),
            max_workers: Some(12),
            min_workers: Some(3),
            ..muru_config::Scaling::default()
        };
        let (spec, processes) = resolve_scaling(Some(&table), 1, "scaling").unwrap();
        assert_eq!(processes, 3, "raised to the floor");
        assert_eq!((spec.min_spare, spec.max_spare), (1, 3));
        assert_eq!(spec.describe(), "spare 3-12 workers, 1-3 idle");
        assert_eq!(
            scaling_table(&spec).unwrap().scale_in_window.as_deref(),
            Some("600s")
        );
        assert!(scaling_table(&ScalingSpec::default()).is_none());

        let refused = |table: muru_config::Scaling, processes: u32| {
            resolve_scaling(Some(&table), processes, "scaling").unwrap_err()
        };
        assert!(
            refused(
                muru_config::Scaling {
                    mode: Some(ScalingMode::Target),
                    ..muru_config::Scaling::default()
                },
                1
            )
            .contains("needs max_workers")
        );
        assert!(
            refused(
                muru_config::Scaling {
                    max_workers: Some(4),
                    ..muru_config::Scaling::default()
                },
                1
            )
            .contains("takes no other key but advisory")
        );
        assert!(
            refused(
                muru_config::Scaling {
                    mode: Some(ScalingMode::Spare),
                    max_workers: Some(4),
                    ..muru_config::Scaling::default()
                },
                5
            )
            .contains("over max_workers")
        );
        assert!(
            refused(
                muru_config::Scaling {
                    mode: Some(ScalingMode::Target),
                    max_workers: Some(4),
                    wait_p95: Some("soon".to_owned()),
                    ..muru_config::Scaling::default()
                },
                1
            )
            .contains("wait_p95")
        );

        // Section 7.4: a group may scale to zero, and only one that does
        // may stop its host when idle.

        let to_zero = muru_config::Scaling {
            mode: Some(ScalingMode::Spare),
            min_workers: Some(0),
            max_workers: Some(4),
            host_idle_timeout: Some("10m".to_owned()),
            ..muru_config::Scaling::default()
        };
        let (spec, processes) = resolve_scaling(Some(&to_zero), 1, "scaling").unwrap();
        assert_eq!((spec.min_workers, processes), (0, 1));
        assert_eq!(spec.host_idle_timeout_ms, Some(600_000));
        assert_eq!(
            scaling_table(&spec).unwrap().host_idle_timeout.as_deref(),
            Some("600s")
        );
        assert!(
            refused(
                muru_config::Scaling {
                    min_workers: Some(1),
                    ..to_zero
                },
                1
            )
            .contains("host_idle_timeout needs min_workers = 0")
        );
    }

    #[test]
    fn a_schedule_is_checked_when_its_release_is_made() {
        let table = |text: &str| {
            toml::from_str::<BTreeMap<String, muru_config::CommandTable>>(text).unwrap()
        };
        let refused = |text: &str| resolve_commands(&table(text)).unwrap_err();

        let commands = resolve_commands(&table(
            r#"
            [clearsessions]
            run = ["python", "manage.py", "clearsessions"]
            timeout = "10m"
            schedule = { cron = "30 3 * * *", timezone = "Australia/Sydney", inputs = { who = "ops" } }
            inputs.who = { required = true }

            [warm]
            run = ["python", "warm.py"]
            timeout = "5m"
            schedule = { at_boot = true }
            "#,
        ))
        .unwrap();
        let schedule = commands[0].schedule.clone().unwrap();
        assert_eq!(schedule.describe(), "30 3 * * * in Australia/Sydney");
        assert_eq!(schedule.inputs, [("who".to_owned(), "ops".to_owned())]);
        assert_eq!(
            commands[1].schedule.as_ref().unwrap().describe(),
            "when the daemon starts"
        );
        assert_eq!(
            resolve_commands(&commands_table_from(&commands)).unwrap(),
            commands
        );

        // A schedule with no timeout, or with a required input no one is
        // there to give, is refused; so is one that names nothing to do.

        assert!(
            refused(
                "[m]
run = ['x']
schedule = { at_boot = true }"
            )
            .contains("a command with a schedule needs a timeout")
        );
        assert!(
            refused(
                "[m]
run = ['x', '{n}']
timeout = '1m'
inputs.n = { required = true }
                 schedule = { cron = '@daily' }"
            )
            .contains("the required input n has no default")
        );
        assert!(
            refused(
                "[m]
run = ['x']
timeout = '1m'
schedule = {}"
            )
            .contains("give cron, at_boot = true, or both")
        );
        assert!(
            refused(
                "[m]
run = ['x']
timeout = '1m'
schedule = { cron = 'often' }"
            )
            .contains("schedule: cron")
        );
        assert!(
            refused(
                "[m]
run = ['x']
timeout = '1m'
schedule = { cron = '@daily', timezone = 'Mars' }"
            )
            .contains("schedule: timezone")
        );
        assert!(
            refused(
                "[m]
run = ['x']
env = { P = '{pw}' }
timeout = '1m'
inputs.pw = { secret = true }
                 schedule = { cron = '@daily', inputs = { pw = 'x' } }"
            )
            .contains("pw is secret: give it in secret_inputs")
        );
    }

    #[test]
    fn a_gate_is_exclusive_and_needs_a_timeout_and_no_input_left_to_give() {
        let table = |text: &str| {
            toml::from_str::<BTreeMap<String, muru_config::CommandTable>>(text).unwrap()
        };
        let refused = |text: &str| resolve_commands(&table(text)).unwrap_err();

        let commands = resolve_commands(&table(
            "[migrate]\nrun = ['x']\ntimeout = '10m'\nbefore_fork = true\nevery_start = true\n\
             [contract]\nrun = ['y']\ntimeout = '10m'\nbefore_promote = true",
        ))
        .unwrap();
        assert!(commands.iter().all(|command| command.exclusive));
        assert!(commands[1].before_fork && commands[1].every_start);
        assert!(commands[0].before_promote);
        assert_eq!(
            resolve_commands(&commands_table_from(&commands)).unwrap(),
            commands
        );

        assert!(refused("[m]\nrun = ['x']\nbefore_fork = true").contains("a gate needs a timeout"));
        assert!(
            refused(
                "[m]\nrun = ['x', '{n}']\ntimeout = '1m'\nbefore_promote = true\n\
                 inputs.n = { required = true }"
            )
            .contains("the required input n needs a default")
        );
        assert!(
            refused("[m]\nrun = ['x']\ntimeout = '1m'\nevery_start = true")
                .contains("every_start is for a before_fork gate")
        );
    }

    #[test]
    fn commands_are_checked_as_they_are_resolved() {
        let table = |text: &str| {
            toml::from_str::<BTreeMap<String, muru_config::CommandTable>>(text).unwrap()
        };
        let resolved = |text: &str| resolve_commands(&table(text));
        let refused = |text: &str| resolved(text).unwrap_err();

        let commands = resolved(
            r#"
            [migrate]
            description = "Apply migrations"
            run = ["python", "manage.py", "migrate"]
            timeout = "10m"
            stop_timeout = "45s"
            exclusive = true

            [add-user]
            run = ["python", "manage.py", "createsuperuser", "--username", "${input:username}"]
            env = { DJANGO_SUPERUSER_PASSWORD = { input = "password" } }
            inputs.username = { required = true, pattern = "[a-z]+" }
            inputs.password = { required = true, secret = true }

            [backup]
            call = "shop.ops:backup"
            inputs.target = { default = "s3://backups" }
            "#,
        )
        .unwrap();
        let names: Vec<&str> = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(names, ["add-user", "backup", "migrate"]);
        assert_eq!(commands[2].timeout_ms, Some(600_000));
        assert_eq!(commands[2].stop_timeout_ms, Some(45_000));
        assert_eq!(commands[1].stop_timeout_ms, None);
        assert!(commands[2].exclusive);
        assert_eq!(commands[1].call.as_deref(), Some("shop.ops:backup"));

        // They export as the tables they came from.

        let exported = commands_table_from(&commands);
        assert_eq!(resolve_commands(&exported).unwrap(), commands);

        // Issue 1034: a command's env takes every form an env table
        // does, and exports with them.

        let formed = resolved(
            r#"
            [train]
            run = ["python", "train.py"]
            inputs.run = { required = true }

            [train.env]
            NAME = { template = "run-${input:run}" }
            BRACES = "run-{run}"
            RUN = { input = "run" }
            MODELS = { place = "models" }
            OUT = { template = "${place:data}/runs/${input:run}" }
            PATH = { template = "${place:tools}/bin:${env:PATH}" }
            TOKEN = { secret = { store = "vault", key = "train/token" }, as = "file" }
            "#,
        )
        .unwrap();
        let env = &formed[0].env;
        let of = |name: &str| env.iter().find(|entry| entry.name == name).unwrap();
        assert_eq!(of("NAME").template.as_deref(), Some("run-${input:run}"));
        assert_eq!(of("BRACES").value.as_deref(), Some("run-{run}"));
        assert_eq!(of("RUN").input.as_deref(), Some("run"));
        assert_eq!(of("RUN").value, None);
        assert_eq!(of("MODELS").place.as_deref(), Some("models:"));
        assert_eq!(
            of("OUT").template.as_deref(),
            Some("${place:data}/runs/${input:run}")
        );
        assert_eq!(of("TOKEN").secret_store.as_deref(), Some("vault"));
        assert!(of("TOKEN").as_file);
        assert_eq!(
            of("TOKEN").describe(),
            "TOKEN=secret vault/train/token as file"
        );
        assert_eq!(
            resolve_commands(&commands_table_from(&formed)).unwrap(),
            formed
        );

        // A record written when a command's env held text alone reads
        // as text.

        let old: crate::model::CommandSpec = serde_json::from_str(
            r#"{"name": "m", "run": ["x"], "env": [["A", "b"], {"name": "C", "place": "models:"}]}"#,
        )
        .unwrap();
        assert_eq!(old.env[0], EnvSpec::plain("A", "b"));
        assert_eq!(old.env[1].place.as_deref(), Some("models:"));

        let env_refused = |env: &str| refused(&format!("[m]\nrun = ['x']\n[m.env]\n{env}"));
        assert!(
            env_refused("A = { template = '${place:data}/${input:who}' }")
                .contains("env.A: ${input:who} names no input of the command")
        );
        assert!(env_refused("A = { template = '$HOME' }").contains("commands.m: env A"));
        assert!(env_refused("A = { place = '../up' }").contains("commands.m: env A"));
        assert!(
            env_refused("A = { secret = { store = '', key = 'k' } }")
                .contains("a secret needs a store and a key")
        );
        assert!(
            env_refused("A = { template = '${env:B}' }\nB = { template = '${env:A}' }")
                .contains("refers to itself through other templates")
        );
        assert!(
            env_refused("MURU_APP = { place = 'models' }")
                .contains("is not a variable name a command can set")
        );

        assert!(refused("[Migrate]\nrun = ['x']").contains("lowercase letters"));
        assert!(refused("[m]\nrun = ['x']\ncall = 'a:b'").contains("not both"));
        assert!(refused("[m]\ndescription = 'nothing'").contains("give run"));
        assert!(refused("[m]\ncall = 'shop.ops'").contains("is not module:function"));
        assert!(refused("[m]\nrun = ['x']\ntimeout = 'soon'").contains("timeout"));
        assert!(
            refused("[m]\nrun = ['x']\nstop_timeout = '0s'")
                .contains("stop_timeout must be longer than nothing")
        );
        assert!(
            refused("[m]\nrun = ['x', '${input:who}']")
                .contains("run: ${input:who} names no input of the command")
        );
        assert!(
            env_refused("A = { input = 'who' }")
                .contains("env.A: input = \"who\" names no input of the command")
        );

        // Braces are text, and a dollar sign that begins no reference,
        // or a prefix that is another's, is refused.

        assert!(resolved("[m]\nrun = ['x', '{who}', '{{', '$$HOME']").is_ok());
        assert!(refused("[m]\nrun = ['sh', '-c', 'echo $HOME']").contains(
            "commands.m: run: the argument \"echo $HOME\" has a $ that begins no reference"
        ));
        assert!(
            refused("[m]\nrun = ['x', '${service:index}']")
                .contains("which belongs in a service's command")
        );
        assert!(
            env_refused("A = { template = '${server:bind}' }")
                .contains("which belongs in the command of a managed HTTP server's release")
        );

        // A secret input is a whole value: not part of a template, and
        // not what a template or an argument refers to.

        let secret = "inputs.pw = { secret = true }";

        assert!(
            refused(&format!(
                "[m]\nrun = ['x']\n{secret}\nenv = {{ A = {{ template = 'p-${{input:pw}}' }} }}"
            ))
            .contains("env.A: the secret input pw is given whole")
        );
        assert!(
            refused(&format!(
                "[m]\nrun = ['x']\n{secret}\n\
                 env = {{ P = {{ input = 'pw' }}, A = {{ template = '${{env:P}}' }} }}"
            ))
            .contains("whose value is a secret")
        );
        assert!(
            refused("[m]\nrun = ['x', '${input:pw}']\ninputs.pw = { secret = true }")
                .contains("run: the secret input pw is given whole")
        );
        assert!(
            refused("[m]\nrun = ['x']\ninputs.n = { required = true, default = 'a' }")
                .contains("a required input has no default")
        );
        assert!(
            refused("[m]\nrun = ['x']\ninputs.n = { pattern = '[0-9]+', default = 'a' }")
                .contains("does not match the pattern")
        );
        assert!(refused("[m]\nrun = ['x']\ninputs.n = { pattern = '(' }").contains("pattern"));
        assert!(refused("[m]\nrun = ['x']\ninputs.2n = {}").contains("letters, digits"));
        assert!(
            refused("[m]\nrun = ['x']\nenv = { MURU_APP = 'x' }")
                .contains("not a variable name a command can set")
        );
    }

    #[test]
    fn a_template_that_refers_to_itself_keeps_the_entries_it_is_laid_over() {
        let template = |name: &str, text: &str| pb::EnvEntry {
            name: name.to_owned(),
            template: text.to_owned(),
            ..Default::default()
        };
        let table: BTreeMap<String, muru_config::EnvValue> = toml::from_str(
            "LIBS = '/project'\n\
             PATH = { template = '${place:tools}/bin:${env:PATH}' }\n\
             KEY = { secret = { store = 'local', key = 'k' } }\n",
        )
        .unwrap();

        // The application's entry reaches the request ahead of the
        // release's own, which stands on it and on the project's.

        let request = [
            template("LIBS", "/app:${env:LIBS}"),
            template("LIBS", "/release:${env:LIBS}"),
            template("PATH", "${place:tools}/bin:${env:PATH}"),
            template("URL", "https://${env:HOST}/"),
        ];
        let (env, layers) =
            resolve_env_specs(&table, "[tool.muru.env]", &request, "--env").unwrap();
        let of = |name: &str| env.iter().find(|entry| entry.name == name).unwrap();

        assert_eq!(
            of("LIBS").declared(),
            [
                muru_config::templates::Declared::Value("/project".to_owned()),
                muru_config::templates::Declared::Template("/app:${env:LIBS}".to_owned()),
                muru_config::templates::Declared::Template("/release:${env:LIBS}".to_owned()),
            ]
        );
        assert_eq!(layers["env.LIBS"], "--env");
        assert_eq!(layers["env.KEY"], "[tool.muru.env]");
        assert_eq!(request_env_layer(true), "the release table");

        // An entry equal to the one below takes its place, so a release
        // exported and applied again adds to PATH once; one that refers
        // to another variable keeps nothing.

        assert!(of("PATH").below.is_empty());
        assert!(of("URL").below.is_empty());
        assert_eq!(of("PATH").places(), ["tools"]);
        assert_eq!(
            env_table_from(&env)["LIBS"],
            muru_config::EnvValue::Template(muru_config::TemplateValue {
                template: "/release:${env:LIBS}".to_owned()
            })
        );

        // What a release cannot have is refused when it is created: a
        // secret in a template, a cycle, and a text that is no template.

        for (entries, why) in [
            (
                vec![template("DB", "db://${env:KEY}@h")],
                "whose value is a secret",
            ),
            (
                vec![template("KEY", "k-${env:KEY}")],
                "whose value is a secret",
            ),
            (
                vec![template("A", "${env:B}"), template("B", "${env:A}")],
                "env A: its template refers to itself through other templates: A -> B -> A",
            ),
            (
                vec![template("A", "$HOME")],
                "has a $ that begins no reference",
            ),
            (
                vec![pb::EnvEntry {
                    place: "data".to_owned(),
                    ..template("A", "x")
                }],
                "a secret, a place or a template, not two of them",
            ),
        ] {
            let error =
                resolve_env_specs(&table, "[tool.muru.env]", &entries, "--env").unwrap_err();
            assert!(error.contains(why), "{error}");
        }
    }

    #[test]
    fn a_managed_server_runs_on_the_sources_venv_a_built_environment_or_none() {
        // Issue 1215: a managed server's interpreter is chosen as a
        // release of workers' is, stopping at an environment.

        let source = tempfile::tempdir().unwrap();
        std::fs::write(
            source.path().join("pyproject.toml"),
            "[project]\nname = 'legacy'\nversion = '0'\n\n[tool.muru.build]\nextras = ['postgres']\n",
        )
        .unwrap();
        let resolve = |build_when: &str| {
            resolve_spec(
                &pb::DeployRequest {
                    app: "legacy".to_owned(),
                    source: source.path().display().to_string(),
                    kind: "http".to_owned(),
                    profile: "gunicorn".to_owned(),
                    command: vec!["gunicorn".to_owned(), "legacy.wsgi".to_owned()],
                    build_when: build_when.to_owned(),
                    build_extras: vec!["redis".to_owned()],
                    ..Default::default()
                },
                &Tables::default(),
                &crate::provision::Provisioning::off(),
            )
            .unwrap()
        };

        // Neither a lock nor a .venv: no interpreter, as before.

        let spec = resolve("");
        assert_eq!(spec.python, PathBuf::new());
        assert!(!spec.build.builds);

        // A lock and no .venv: an environment built from the lock, with
        // the project's build table and the flags beside it; with
        // provisioning off no interpreter is chosen for it here.

        std::fs::write(source.path().join("uv.lock"), "version = 1\n").unwrap();
        let spec = resolve("");
        assert_eq!(spec.python, PathBuf::new());
        assert!(spec.build.builds);
        assert_eq!(spec.build.when, muru_config::BuildWhen::Auto);
        assert_eq!(spec.build.extras, ["postgres", "redis"]);
        assert!(!resolve("never").build.builds);

        // The source's .venv, which a build that always builds passes
        // over.

        let bin = source.path().join(".venv").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("python"), "").unwrap();
        let spec = resolve("");
        assert_eq!(
            spec.python,
            source
                .path()
                .canonicalize()
                .unwrap()
                .join(".venv/bin/python")
        );
        assert!(!spec.build.builds);

        let spec = resolve("always");
        assert_eq!(spec.python, PathBuf::new());
        assert!(spec.build.builds);
    }

    #[test]
    fn a_managed_servers_environment_is_built_on_the_build_with_the_gil() {
        // Issue 1218: the Python a managed server's environment is built
        // on is the one a release of workers' would be, the build with
        // the GIL for requires-python, where it was left to uv.

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("legacy");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(
            source.join("pyproject.toml"),
            "[project]\nname = 'legacy'\nversion = '0'\nrequires-python = '>=3.12'\n",
        )
        .unwrap();
        std::fs::write(source.join("uv.lock"), "version = 1\n").unwrap();

        // A uv that finds a Python for `>=3.12+gil` alone, written by a
        // shell rather than by this process, so that no descriptor of a
        // test open on it for writing makes running it fail with ETXTBSY
        // (issue 1139).

        let fake = dir.path().join("uv");
        let script = "#!/bin/sh\ncase \"$*\" in\n*'python find >=3.12+gil '*) echo /opt/python3.15/bin/python3.15;;\n\
             *'python find'*) echo 'error: No interpreter found' >&2; exit 2;;\nesac\n";

        let written = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && /bin/chmod 755 \"$1\"",
                "sh",
            ])
            .arg(&fake)
            .arg(script)
            .status()
            .unwrap();

        assert!(
            written.success(),
            "writing the fake uv at {}",
            fake.display()
        );

        let provisioning = crate::provision::Provisioning {
            uv: muru_provision::Uv::find(Some(&fake)),
            active: true,
            ..crate::provision::Provisioning::off()
        };
        let spec = resolve_spec(
            &pb::DeployRequest {
                app: "legacy".to_owned(),
                source: source.display().to_string(),
                kind: "http".to_owned(),
                profile: "gunicorn".to_owned(),
                command: vec!["gunicorn".to_owned(), "legacy.wsgi".to_owned()],
                ..Default::default()
            },
            &Tables::default(),
            &provisioning,
        )
        .unwrap();

        assert!(spec.build.builds);
        assert_eq!(spec.python, PathBuf::from("/opt/python3.15/bin/python3.15"));
    }
}
