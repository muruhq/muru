//! Client classes and rate limits for the edge (design specification
//! sections 4.14 and 4.15), from the daemon's own configuration file and,
//! after its, from applied files. A class's list files are read relative
//! to the daemon file's directory and read again when they change; a
//! limit that starts refusing requests is an event.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use muru_config::{ClientClass, RateLimit};
use muru_proto::edge::v1 as pb;

use crate::config::{Action, Change};
use crate::model::ReleaseSpec;
use crate::store::Store;

/// How long a limit must have refused nothing before refusing again is a
/// new ratelimit.enforcing event.
const QUIET_FOR: Duration = Duration::from_secs(60);

/// The daemon file's classes and limits, with the directory its list
/// files are relative to.
#[derive(Debug, Clone, Default)]
pub struct FileRules {
    /// The `[[client_class]]` rules, in order.
    pub classes: Vec<ClientClass>,
    /// The `[rate_limit.NAME]` tables.
    pub limits: BTreeMap<String, RateLimit>,
    /// The daemon file's directory.
    pub directory: PathBuf,
}

impl FileRules {
    /// The names the file defines, for checking what applied files name.
    pub fn defined(&self) -> crate::config::Defined {
        crate::config::Defined {
            rate_limits: self.limits.keys().cloned().collect(),
            client_classes: self
                .classes
                .iter()
                .map(|class| class.name.clone())
                .collect(),
            ..crate::config::Defined::default()
        }
    }

    /// Why the file's rate limits cannot stand (ADR 0123): each names a
    /// class that no rule of the node defines and that applications
    /// define for themselves, which a limit never sees.
    pub fn scoped_refusals(&self, store: &Store) -> Vec<String> {
        let scoped = scoped_names(store);
        let node: BTreeSet<String> = self
            .classes
            .iter()
            .map(|class| class.name.clone())
            .chain(
                store
                    .client_classes()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(_, class)| class.name),
            )
            .collect();
        let mut refusals = Vec::new();

        for (name, limit) in &self.limits {
            let classes = limit
                .matches
                .as_ref()
                .map_or(&[][..], |matches| &matches.client_class[..]);

            for class in classes.iter().filter(|class| !node.contains(*class)) {
                if let Some(apps) = scoped.get(class) {
                    refusals.push(format!(
                        "rate_limit {name}: {}",
                        scoped_refusal(class, apps, "a rate limit")
                    ));
                }
            }
        }

        refusals
    }

    /// The classes and limits for the edge: the file's, then the applied
    /// files' from `store`, a name the file defines staying the file's.
    /// An error is the file's own; when the applied ones cannot be read,
    /// they are left out with a warning.
    pub fn policies(&self, store: &Store) -> Result<ClientPolicies, String> {
        let alone = ClientPolicies::resolve(&self.classes, &self.limits, &self.directory)?;
        let applied = store.client_classes().unwrap_or_default();
        let applied_limits = store.rate_limits().unwrap_or_default();

        if applied.is_empty() && applied_limits.is_empty() {
            return Ok(alone);
        }

        let mut classes = self.classes.clone();
        let mut limits = self.limits.clone();

        for (_, class) in applied {
            if classes.iter().any(|defined| defined.name == class.name) {
                tracing::warn!(class = %class.name, "the daemon's file defines an applied client class too; its rule stands");
            } else {
                classes.push(class);
            }
        }

        for (name, limit) in applied_limits {
            match limits.entry(name) {
                Entry::Occupied(entry) => {
                    tracing::warn!(limit = %entry.key(), "the daemon's file defines an applied rate limit too; its table stands");
                }
                Entry::Vacant(entry) => {
                    entry.insert(limit);
                }
            }
        }

        match ClientPolicies::resolve(&classes, &limits, &self.directory) {
            Ok(policies) => Ok(policies),
            Err(error) => {
                tracing::warn!(%error, "the applied client classes and rate limits are left out");
                Ok(alone)
            }
        }
    }
}

/// One level of the client classes that apply to one application (ADR
/// 0123): the rules one file gives, and how the level is named when a
/// class of it is replaced or replaces another.
#[derive(Debug, Clone, Default)]
pub struct Level {
    /// The rules, in order.
    pub classes: Vec<ClientClass>,
    /// The directory the rules' list files are relative to.
    pub directory: PathBuf,
    /// The level's definition of a class, as the subject of a line:
    /// `the project's definition`.
    pub definition: String,
    /// The level as what replaces a definition below it:
    /// `muru.local.toml`.
    pub by: String,
}

/// The classes of several levels as one list.
#[derive(Debug, Clone, Default)]
pub struct Layered {
    /// The rules in the order they are tried, each with the directory
    /// of its list files: every level's in turn, less those whose name a
    /// level above has.
    pub classes: Vec<(ClientClass, PathBuf)>,
    /// One line for each definition a level above replaced.
    pub replaced: Vec<String>,
    /// Each class that stands, with the level that defines it, as
    /// [`Level::by`] names it.
    pub sources: Vec<(String, String)>,
}

impl Layered {
    /// The names of the classes that stand.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.classes.iter().map(|(class, _)| class.name.as_str())
    }
}

/// Lay the levels of an application's classes over each other, the
/// highest first: a name a higher level has replaces the same name
/// below it whole. `above` are the names a level tried before all of
/// these has, the node's under a daemon, which replace them too and are
/// named `above_by`. `of` is added to each line after the class's name:
/// ` of shop` under a daemon, nothing where one application runs.
pub fn layer(levels: &[Level], above: &[String], above_by: &str, of: &str) -> Layered {
    let mut layered = Layered::default();
    let mut taken: BTreeMap<String, String> = above
        .iter()
        .map(|name| (name.clone(), above_by.to_owned()))
        .collect();

    for level in levels {
        for class in &level.classes {
            match taken.get(&class.name) {
                Some(by) => layered.replaced.push(format!(
                    "client class {}{of}: {} is replaced by {by}",
                    class.name, level.definition
                )),
                None => {
                    layered
                        .classes
                        .push((class.clone(), level.directory.clone()));
                    layered.sources.push((class.name.clone(), level.by.clone()));
                }
            }
        }

        for class in &level.classes {
            taken
                .entry(class.name.clone())
                .or_insert_with(|| level.by.clone());
        }
    }

    layered
}

/// The levels of one application's own classes under a daemon (ADR
/// 0123): its table's on the node, whose lists have absolute paths, then
/// its project's, whose lists are in the release's `source`. A class
/// the node defines, one of `node`, replaces both.
pub fn of_app(
    app: &str,
    own: &[ClientClass],
    project: &[ClientClass],
    source: &Path,
    node: &[String],
) -> Layered {
    layer(
        &levels_of_app(app, own, project, source),
        node,
        "the node's client class of that name",
        &format!(" of {app}"),
    )
}

/// The levels [`of_app`] lays over each other.
fn levels_of_app(
    app: &str,
    own: &[ClientClass],
    project: &[ClientClass],
    source: &Path,
) -> [Level; 2] {
    [
        Level {
            classes: own.to_vec(),
            directory: PathBuf::from("/"),
            definition: format!("the definition of [[app.{app}.client_class]]"),
            by: format!("[[app.{app}.client_class]]"),
        },
        Level {
            classes: project.to_vec(),
            directory: source.to_path_buf(),
            definition: "the project's definition".to_owned(),
            by: "the project".to_owned(),
        },
    ]
}

/// The applications that define each client class for themselves (ADR
/// 0123), by the class: in their table on the node, or in the project
/// of the release that serves.
pub fn scoped_names(store: &Store) -> BTreeMap<String, BTreeSet<String>> {
    let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for app in store.apps().unwrap_or_default() {
        let project = app
            .current
            .as_ref()
            .and_then(|id| store.release(&app.name, id).ok())
            .map(|release| release.spec.client_classes)
            .unwrap_or_default();

        for class in app.settings.client_classes.iter().chain(&project) {
            names
                .entry(class.name.clone())
                .or_default()
                .insert(app.name.clone());
        }
    }

    names
}

/// Why something that acts before or outside one application cannot
/// name a class only applications define: `what` is `a rate limit`.
pub fn scoped_refusal(class: &str, apps: &BTreeSet<String>, what: &str) -> String {
    let names: Vec<&str> = apps.iter().map(String::as_str).collect();

    let listed = match names.as_slice() {
        [one] => format!("the application {one}"),
        [rest @ .., last] => format!("the applications {} and {last}", rest.join(", ")),
        [] => "applications".to_owned(),
    };

    format!(
        "client class {class} is defined only by {listed}; {what} can name only a node-wide \
         class"
    )
}

/// What a class's rule matches on, as a phrase.
pub fn describe(class: &ClientClass) -> String {
    crate::config::describe_class(class)
}

/// The line for a class that a worker group or a requests rule names
/// and no level defines (ADR 0123): a warning, since the same project
/// runs where an operator defines the class and where nobody does.
pub fn undefined_line(class: &str, what: &str, takes: &str) -> String {
    format!(
        "client class {class} is named by {what}, but no [[client_class]] defines it, so \
         {takes}"
    )
}

/// The warnings for the classes `groups` and `rules` name that are not
/// among `defined`: one for each group and each rule that names one.
pub fn undefined(
    groups: &[(String, Vec<String>)],
    rules: &[muru_config::RequestRule],
    defined: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    named_undefined(groups, rules, defined)
        .iter()
        .map(|named| undefined_line(&named.class, &named.what, named.takes))
        .collect()
}

/// What naming a class nothing defines comes to for a worker group.
const GROUP_TAKES: &str = "the group takes no requests for it";

/// What it comes to for a requests rule.
const RULE_TAKES: &str = "the rule applies to no request for it";

/// A class that a worker group or a requests rule names and no level
/// defines.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    class: String,
    /// What names it: `group crawlers`.
    what: String,
    /// What that comes to.
    takes: &'static str,
}

/// The classes `groups` and `rules` name that are not among `defined`,
/// each with what names it, the groups first.
fn named_undefined(
    groups: &[(String, Vec<String>)],
    rules: &[muru_config::RequestRule],
    defined: &dyn Fn(&str) -> bool,
) -> Vec<Named> {
    let mut named = Vec::new();
    let missing = |class: &&String| class.as_str() != "default" && !defined(class);

    for (name, classes) in groups {
        for class in classes.iter().filter(missing) {
            named.push(Named {
                class: class.clone(),
                what: format!("group {name}"),
                takes: GROUP_TAKES,
            });
        }
    }

    for rule in rules {
        let classes = rule
            .matches
            .as_ref()
            .map_or(&[][..], |matches| &matches.client_class[..]);

        for class in classes.iter().filter(missing) {
            named.push(Named {
                class: class.clone(),
                what: format!("the requests rule {}", crate::requests::name(rule)),
                takes: RULE_TAKES,
            });
        }
    }

    named
}

/// A class that a release names and nothing defines, with everything of
/// the release that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undefined {
    /// The class.
    pub class: String,
    named: Vec<Named>,
}

impl Undefined {
    /// One warning for each group and rule that names the class, as a
    /// deploy gives them.
    pub fn lines(&self) -> Vec<String> {
        self.named
            .iter()
            .map(|named| undefined_line(&named.class, &named.what, named.takes))
            .collect()
    }

    /// The class as `muructl release show` lists it.
    pub fn row(&self) -> String {
        format!("{} (not defined; named by {})", self.class, self.namers())
    }

    /// The class, what names it and what that comes to, as the event
    /// says it.
    pub fn message(&self) -> String {
        let count = |takes: &str| {
            self.named
                .iter()
                .filter(|named| named.takes == takes)
                .count()
        };
        let mut takes = Vec::new();

        match count(GROUP_TAKES) {
            0 => {}
            1 => takes.push(GROUP_TAKES),
            _ => takes.push("the groups take no requests for it"),
        }

        match count(RULE_TAKES) {
            0 => {}
            1 => takes.push(RULE_TAKES),
            _ => takes.push("the rules apply to no request for it"),
        }

        undefined_line(&self.class, &self.namers(), &takes.join(" and "))
    }

    fn namers(&self) -> String {
        let names: Vec<&str> = self.named.iter().map(|named| named.what.as_str()).collect();

        match names.as_slice() {
            [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            names => names.concat(),
        }
    }
}

/// A release with what it takes to tell which classes apply to its
/// requests: its application's classes on the node, its project's, and
/// what its worker groups and requests rules name.
#[derive(Debug, Clone)]
pub struct Classed {
    /// The application.
    pub app: String,
    /// The release.
    pub id: String,
    own: Vec<ClientClass>,
    spec: ReleaseSpec,
}

impl Classed {
    /// The release `id` of `app`, whose table on the node has the
    /// classes `own`.
    pub fn new(app: &str, id: &str, own: &[ClientClass], spec: &ReleaseSpec) -> Self {
        Self {
            app: app.to_owned(),
            id: id.to_owned(),
            own: own.to_vec(),
            spec: spec.clone(),
        }
    }

    /// The application's own classes over each other, on a node that
    /// defines the classes `node`.
    pub fn layered(&self, node: &[String]) -> Layered {
        of_app(
            &self.app,
            &self.own,
            &self.spec.client_classes,
            &self.spec.source,
            node,
        )
    }

    /// The classes its groups and rules name that nothing defines, on a
    /// node that defines the classes `node`.
    pub fn undefined(&self, node: &[String]) -> Vec<Undefined> {
        let layered = self.layered(node);
        let groups: Vec<(String, Vec<String>)> = self
            .spec
            .groups
            .iter()
            .map(|group| (group.name.clone(), group.client_class.clone()))
            .collect();
        let named = named_undefined(&groups, &self.spec.requests, &|class| {
            node.iter().any(|name| name == class) || layered.names().any(|name| name == class)
        });
        let mut undefined: Vec<Undefined> = Vec::new();

        for named in named {
            match undefined
                .iter_mut()
                .find(|undefined| undefined.class == named.class)
            {
                Some(undefined) => undefined.named.push(named),
                None => undefined.push(Undefined {
                    class: named.class.clone(),
                    named: vec![named],
                }),
            }
        }

        undefined
    }

    /// The level's definition of `class` as the subject of a line, for
    /// the level that [`Layered::sources`] names `by`.
    fn definition(&self, by: &str) -> String {
        levels_of_app(
            &self.app,
            &self.own,
            &self.spec.client_classes,
            &self.spec.source,
        )
        .into_iter()
        .find(|level| level.by == by)
        .map(|level| level.definition)
        .unwrap_or_default()
    }
}

/// The releases that take requests, with what tells which classes apply
/// to theirs.
pub fn taking_requests(store: &Store, changes: &[Change]) -> Vec<Classed> {
    taking(store, changes)
        .into_iter()
        .map(|release| {
            Classed::new(
                &release.app.name,
                &release.id,
                &release.app.settings.client_classes,
                &release.spec,
            )
        })
        .collect()
}

/// A release that takes requests.
#[derive(Debug, Clone)]
pub struct Taking {
    /// Its application's record.
    pub app: crate::model::App,
    /// The release.
    pub id: String,
    /// What it is.
    pub spec: ReleaseSpec,
}

/// The releases that take requests: each application's serving release,
/// those a route's traffic policy gives a share or a class, with the
/// active overlays laid over the routes, and the candidates of the
/// rollouts under way. With planned `changes` made, the serving release
/// is the one they leave.
pub fn taking(store: &Store, changes: &[Change]) -> Vec<Taking> {
    let overlays = store.overlays().unwrap_or_default();
    let states = store.overlay_states().unwrap_or_default();
    let mut routes = store.routes().unwrap_or_default();
    crate::overlays::apply_routes(&mut routes, &crate::overlays::ordered(&overlays, &states));

    let mut named: BTreeSet<(String, String)> = store
        .rollouts(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|rollout| rollout.state.is_active())
        .map(|rollout| (rollout.app, rollout.candidate))
        .collect();

    for route in &routes {
        let Some(traffic) = &route.traffic else {
            continue;
        };

        let shares = traffic
            .split
            .iter()
            .filter(|(_, share)| **share > 0)
            .map(|(release, _)| release);

        for release in shares.chain(traffic.classes.values()) {
            for app in crate::daemon::route_apps(route) {
                named.insert((app.to_owned(), release.clone()));
            }
        }
    }

    let mut made: BTreeMap<(String, String), ReleaseSpec> = BTreeMap::new();
    let mut serving: BTreeMap<String, String> = BTreeMap::new();
    let mut removed = BTreeSet::new();

    for change in changes {
        match &change.action {
            Action::Deploy {
                app,
                id,
                spec,
                added,
            } => {
                made.insert((app.clone(), id.clone()), (**spec).clone());

                if *added == crate::config::Added::Serving {
                    serving.insert(app.clone(), id.clone());
                }
            }
            Action::Promote { app, id } => {
                serving.insert(app.clone(), id.clone());
            }
            Action::RemoveApp { app } => {
                removed.insert(app.clone());
            }
            _ => {}
        }
    }

    let mut taking = Vec::new();

    for app in store.apps().unwrap_or_default() {
        if removed.contains(&app.name) {
            continue;
        }

        let name = app.name.clone();
        let current = serving.remove(&name).or_else(|| app.current.clone());
        let after = crate::config::app_after(Some(app), &name, changes);
        let ids: BTreeSet<String> = named
            .iter()
            .filter(|(app, _)| *app == name)
            .map(|(_, id)| id.clone())
            .chain(current)
            .collect();

        for id in ids {
            let spec = made
                .get(&(name.clone(), id.clone()))
                .cloned()
                .or_else(|| store.release(&name, &id).ok().map(|release| release.spec));

            if let Some(spec) = spec {
                taking.push(Taking {
                    app: after.clone(),
                    id,
                    spec,
                });
            }
        }
    }

    taking
}

/// What a change to the node's classes does to the applications that
/// have some of the same names or name them (issues 1424 and 1425).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeChange {
    /// One line for each application's definition that the node's now
    /// replaces, and for each that is in force again.
    pub notes: Vec<String>,
    /// One line for each group and rule that names a class nothing
    /// defines any more.
    pub warnings: Vec<String>,
}

/// What going from the node's classes `before` to those `after` does to
/// the releases that take requests. `were` are the releases as they
/// are, and `taking` as they will be, the same when only the node's
/// classes change. What was so already is not said.
pub fn node_change(
    were: &[Classed],
    before: &[String],
    taking: &[Classed],
    after: &[String],
) -> NodeChange {
    let mut change = NodeChange::default();
    let mut note = |line: String| {
        if !change.notes.contains(&line) {
            change.notes.push(line);
        }
    };

    for release in taking {
        let app = &release.app;

        for (class, by) in release.layered(before).sources {
            if after.contains(&class) {
                note(format!(
                    "client class {class} of {app}: {} is replaced by the node's client class \
                     of that name",
                    release.definition(&by)
                ));
            }
        }

        for (class, by) in release.layered(after).sources {
            if before.contains(&class) {
                note(format!(
                    "client class {class} of {app}: {} is in force again, as the node no \
                     longer defines a client class of that name",
                    release.definition(&by)
                ));
            }
        }
    }

    for release in taking {
        let already: Vec<String> = were
            .iter()
            .filter(|was| was.app == release.app && was.id == release.id)
            .flat_map(|was| was.undefined(before))
            .map(|undefined| undefined.class)
            .collect();

        for undefined in release.undefined(after) {
            if !already.contains(&undefined.class) {
                change.warnings.extend(
                    undefined
                        .lines()
                        .iter()
                        .map(|line| format!("{}@{}: {line}", release.app, release.id)),
                );
            }
        }
    }

    change
}

/// The names of the node's classes: those of the daemon's file, `file`,
/// and the applied ones, with planned `changes` made.
pub fn node_names(file: &[String], store: &Store, changes: &[Change]) -> Vec<String> {
    let mut applied: BTreeSet<String> = store
        .client_classes()
        .unwrap_or_default()
        .into_iter()
        .map(|(_, class)| class.name)
        .collect();

    for change in changes {
        match &change.action {
            Action::PutClientClass { class, .. } => {
                applied.insert(class.name.clone());
            }
            Action::RemoveClientClass { name } => {
                applied.remove(name);
            }
            _ => {}
        }
    }

    file.iter()
        .cloned()
        .chain(applied.into_iter().filter(|name| !file.contains(name)))
        .collect()
}

/// The key under which the node remembers the classes that releases
/// name and nothing defines.
const REMEMBERED: &str = "client_class.undefined";

/// The classes that releases which take requests name and nothing
/// defines (issue 1425), as they were when last looked at, which the
/// store remembers, so that a daemon that starts again says nothing of
/// one that was there before.
#[derive(Debug, Default)]
pub struct UndefinedWatch {
    /// Each as the application, the release and the class; none until
    /// the store has been read.
    seen: Option<BTreeSet<(String, String, String)>>,
}

/// A class that began or ceased to be named and not defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndefinedEvent {
    /// The event's type.
    pub kind: &'static str,
    /// `APP@RELEASE`.
    pub subject: String,
    /// Its level.
    pub level: &'static str,
    /// What it says.
    pub message: String,
}

impl UndefinedWatch {
    /// Look again, on a node that defines the classes `node`: what began
    /// and what ended since the last look.
    pub fn observe(&mut self, store: &Store, node: &[String]) -> Vec<UndefinedEvent> {
        let seen = self.seen.take().unwrap_or_else(|| {
            store
                .node_value(REMEMBERED)
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default()
        });
        let taking = taking_requests(store, &[]);
        let mut now = BTreeSet::new();
        let mut events = Vec::new();

        for release in &taking {
            for undefined in release.undefined(node) {
                let key = (
                    release.app.clone(),
                    release.id.clone(),
                    undefined.class.clone(),
                );

                if !seen.contains(&key) {
                    events.push(UndefinedEvent {
                        kind: "client_class.undefined",
                        subject: format!("{}@{}", release.app, release.id),
                        level: "warning",
                        message: undefined.message(),
                    });
                }

                now.insert(key);
            }
        }

        for (app, id, class) in seen.difference(&now) {
            let takes = taking
                .iter()
                .any(|release| release.app == *app && release.id == *id);

            events.push(UndefinedEvent {
                kind: "client_class.resolved",
                subject: format!("{app}@{id}"),
                level: "info",
                message: if takes {
                    format!("client class {class} is defined now")
                } else {
                    format!(
                        "the release takes no requests any more, and so none are missed for \
                         want of client class {class}"
                    )
                },
            });
        }

        if now != seen
            && let Ok(text) = serde_json::to_string(&now)
            && let Err(error) = store.set_node_value(REMEMBERED, &text)
        {
            tracing::warn!(%error, "the client classes that nothing defines could not be recorded");
        }

        self.seen = Some(now);
        events
    }
}

/// The classes and limits as the edge gets them, with the list files
/// they were read from.
#[derive(Debug, Default)]
pub struct ClientPolicies {
    /// Each class with the directory its list files are relative to.
    classes: Vec<(ClientClass, PathBuf)>,
    /// The classification rules for the snapshot.
    pub classes_message: Vec<pb::ClientClass>,
    /// The rate limits for the snapshot.
    pub limits_message: Vec<pb::RateLimit>,
    lists: Vec<(PathBuf, Option<SystemTime>)>,
}

impl ClientPolicies {
    /// Check the classes and limits and read the classes' list files,
    /// relative to `directory`.
    pub fn resolve(
        classes: &[ClientClass],
        limits: &BTreeMap<String, RateLimit>,
        directory: &Path,
    ) -> Result<Self, String> {
        let mut limits_message = Vec::new();

        for (name, limit) in limits {
            let settings = muru_config::check_rate_limit(name, limit)?;
            limits_message.push(pb::RateLimit {
                name: name.clone(),
                classes: settings.classes,
                key: settings.key,
                per_second: settings.per_second,
                burst: settings.burst,
                action: settings.action,
                max_delay_ms: settings.max_delay.as_millis() as u64,
                ipv4_prefix: u32::from(settings.ipv4_prefix),
                ipv6_prefix: u32::from(settings.ipv6_prefix),
                headers: settings.headers,
            });
        }

        let mut policies = Self {
            classes: classes
                .iter()
                .map(|class| (class.clone(), directory.to_path_buf()))
                .collect(),
            classes_message: Vec::new(),
            limits_message,
            lists: Vec::new(),
        };
        policies.read_classes()?;
        Ok(policies)
    }

    /// One application's own classes (ADR 0123), each with the
    /// directory its list files are relative to, checked and read.
    pub fn scoped(classes: Vec<(ClientClass, PathBuf)>) -> Result<Self, String> {
        let mut policies = Self {
            classes,
            classes_message: Vec::new(),
            limits_message: Vec::new(),
            lists: Vec::new(),
        };
        policies.read_classes()?;
        Ok(policies)
    }

    /// Whether there is no class.
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// Read the list files again when one has changed since they were
    /// read; the changed files when any had.
    pub fn refresh(&mut self) -> Result<Vec<PathBuf>, String> {
        let changed: Vec<PathBuf> = self
            .lists
            .iter()
            .filter(|(path, modified)| modified_time(path) != *modified)
            .map(|(path, _)| path.clone())
            .collect();

        if !changed.is_empty() {
            self.read_classes()?;
        }

        Ok(changed)
    }

    fn read_classes(&mut self) -> Result<(), String> {
        let mut messages = Vec::new();
        let mut lists = Vec::new();

        for (class, directory) in &self.classes {
            muru_config::check_client_class(class)?;
            let mut user_agents = class.user_agent.clone();
            let mut addresses = class.addresses.clone();
            let mut ja4 = class.ja4.clone();

            for (list, into) in [
                (&class.user_agent_list, &mut user_agents),
                (&class.address_list, &mut addresses),
                (&class.ja4_list, &mut ja4),
            ] {
                if let Some(list) = list {
                    let path = directory.join(list);
                    lists.push((path.clone(), modified_time(&path)));
                    into.extend(read_list(&path).map_err(|error| {
                        format!("client_class {}: {}: {error}", class.name, path.display())
                    })?);
                }
            }

            // An input taken from a list file that holds no entries
            // matches nothing, rather than dropping out of the rule.

            let empty_list = (class.user_agent_list.is_some()
                && user_agents.is_empty()
                && class.user_agent_regex.is_empty())
                || (class.address_list.is_some() && addresses.is_empty())
                || (class.ja4_list.is_some() && ja4.is_empty());

            messages.push(pb::ClientClass {
                name: class.name.clone(),
                user_agents,
                user_agent_regexes: class.user_agent_regex.clone(),
                addresses,
                headers: class
                    .headers
                    .iter()
                    .map(|(name, pattern)| (name.to_ascii_lowercase(), pattern.clone()))
                    .collect(),
                cookies: class.cookies.clone().into_iter().collect(),
                verify_domains: class.verify_domains.clone(),
                ja4,
                empty_list,
            });
        }

        // The edge's own parsing checks the addresses and expressions.

        muru_edge::classify::Classifier::from_messages(&messages)?;
        self.classes_message = messages;
        self.lists = lists;
        Ok(())
    }
}

fn modified_time(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// A list file's entries: one a line, blank lines and lines starting
/// with # left out.
fn read_list(path: &Path) -> std::io::Result<Vec<String>> {
    Ok(std::fs::read_to_string(path)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// Which limits are refusing or holding requests, from the edge's
/// counters, so that a limit starting to do so is an event.
#[derive(Debug, Default)]
pub struct Enforcement {
    seen: HashMap<String, (f64, Option<Instant>)>,
}

impl Enforcement {
    /// The limits that began refusing or delaying requests since the
    /// last look, after a quiet minute or more, with how many they have
    /// refused or delayed since.
    pub fn observe(
        &mut self,
        samples: &[muru_edge::metrics::Sample],
        now: Instant,
    ) -> Vec<(String, f64)> {
        let mut totals: HashMap<String, f64> = HashMap::new();

        for sample in samples {
            if sample.name != "muru_rate_limited_total" {
                continue;
            }

            let label = |name: &str| {
                sample
                    .labels
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default()
            };

            if label("action") != "logged" {
                *totals.entry(label("limit")).or_default() += sample.value;
            }
        }

        let mut began = Vec::new();

        for (limit, total) in totals {
            let (previous, last) = self.seen.get(&limit).copied().unwrap_or((0.0, None));

            if total > previous {
                if last.is_none_or(|last| now.saturating_duration_since(last) >= QUIET_FOR) {
                    began.push((limit.clone(), total - previous));
                }

                self.seen.insert(limit, (total, Some(now)));
            } else {
                self.seen.insert(limit, (total, last));
            }
        }

        began.sort_by(|a, b| a.0.cmp(&b.0));
        began
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_above_replaces_a_class_by_name_and_says_so() {
        let class = |name: &str, agent: &str| ClientClass {
            name: name.to_owned(),
            user_agent: vec![agent.to_owned()],
            ..ClientClass::default()
        };
        let layered = of_app(
            "shop",
            &[
                class("ai-crawler", "PerplexityBot"),
                class("tester", "curl"),
            ],
            &[
                class("ai-crawler", "GPTBot"),
                class("partner", "Partner"),
                class("search-bot", "Bingbot"),
            ],
            Path::new("/srv/shop"),
            &["search-bot".to_owned()],
        );

        // The table's rules come first, then the project's that nothing
        // above replaced, each with the directory of its lists.

        assert_eq!(
            layered.names().collect::<Vec<_>>(),
            vec!["ai-crawler", "tester", "partner"]
        );
        assert_eq!(layered.classes[0].0.user_agent, vec!["PerplexityBot"]);
        assert_eq!(layered.classes[2].1, Path::new("/srv/shop"));
        assert_eq!(
            layered.sources[2],
            ("partner".to_owned(), "the project".to_owned())
        );
        assert_eq!(
            layered.replaced,
            vec![
                "client class ai-crawler of shop: the project's definition is replaced by \
                 [[app.shop.client_class]]",
                "client class search-bot of shop: the project's definition is replaced by the \
                 node's client class of that name",
            ]
        );

        // A group or a rule naming a class nothing defines is a warning
        // that names it.

        let rule: muru_config::RequestRule =
            toml::from_str("paths = ['/api']\nmatch = { client_class = ['robots'] }").unwrap();
        let lines = undefined(
            &[(
                "crawlers".to_owned(),
                vec!["ai-crawler".to_owned(), "bots".to_owned()],
            )],
            &[rule],
            &|class| layered.names().any(|name| name == class),
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("client class bots is named by group crawlers, but no"));
        assert!(lines[1].starts_with("client class robots is named by the requests rule /api"));

        // What a node-wide object is told of a class of applications.

        let apps: BTreeSet<String> = ["shop".to_owned(), "blog".to_owned()].into();
        assert_eq!(
            scoped_refusal("ai-crawler", &apps, "a rate limit"),
            "client class ai-crawler is defined only by the applications blog and shop; a rate \
             limit can name only a node-wide class"
        );
    }

    /// A worker group that takes the client class `class`.
    fn group(name: &str, class: &str) -> crate::model::GroupSpec {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "paths": [],
            "client_class": [class],
            "processes": 1,
            "threads": 1,
            "sync_threads": 1,
            "concurrency": 1,
        }))
        .unwrap()
    }

    /// A store with `shop`, which serves r1: its project defines
    /// `ai-crawler`, and a group and a rule name it and `search-bot`.
    fn shop_store() -> Store {
        let spec = ReleaseSpec {
            client_classes: vec![ClientClass {
                name: "ai-crawler".to_owned(),
                user_agent: vec!["GPTBot".to_owned()],
                ..ClientClass::default()
            }],
            requests: vec![
                toml::from_str("paths = ['/api']\nmatch = { client_class = ['search-bot'] }")
                    .unwrap(),
            ],
            groups: vec![
                group("crawlers", "ai-crawler"),
                group("verified", "search-bot"),
            ],
            ..crate::store::tests::spec()
        };

        let store = Store::in_memory().unwrap();
        store.ensure_app("shop").unwrap();
        store.create_release("shop", "r1", &spec).unwrap();
        store.set_app_releases("shop", Some("r1"), None).unwrap();
        store
    }

    #[test]
    fn a_change_to_the_nodes_classes_says_what_it_does_to_the_applications() {
        let store = shop_store();
        let taking = taking_requests(&store, &[]);
        let change = |before: &[&str], after: &[&str]| {
            let names =
                |names: &[&str]| -> Vec<String> { names.iter().map(|&n| n.to_owned()).collect() };
            node_change(&taking, &names(before), &taking, &names(after))
        };

        // The node's class replaces the project's, and gives it back.

        assert_eq!(
            change(&["search-bot"], &["search-bot", "ai-crawler"]),
            NodeChange {
                notes: vec![
                    "client class ai-crawler of shop: the project's definition is replaced by \
                     the node's client class of that name"
                        .to_owned()
                ],
                warnings: Vec::new(),
            }
        );
        assert_eq!(
            change(&["search-bot", "ai-crawler"], &["search-bot"]).notes,
            [
                "client class ai-crawler of shop: the project's definition is in force again, as \
                 the node no longer defines a client class of that name"
            ]
        );

        // What was so already is not said, and neither is a class that
        // concerns no application.

        for (before, after) in [
            (&["ai-crawler"][..], &["ai-crawler"][..]),
            (&[], &[]),
            (&["search-bot"], &["search-bot", "other"]),
        ] {
            assert_eq!(change(before, after), NodeChange::default());
        }

        // A class taken away that a group and a rule name.

        assert_eq!(
            change(&["search-bot"], &[]).warnings,
            [
                "shop@r1: client class search-bot is named by group verified, but no \
                 [[client_class]] defines it, so the group takes no requests for it",
                "shop@r1: client class search-bot is named by the requests rule /api \
                 client_class search-bot, but no [[client_class]] defines it, so the rule \
                 applies to no request for it",
            ]
        );
    }

    #[test]
    fn a_class_nothing_defines_is_an_event_when_it_begins_and_when_it_ends() {
        let store = shop_store();
        let node = ["search-bot".to_owned()];
        let mut watch = UndefinedWatch::default();
        let kinds = |events: &[UndefinedEvent]| -> Vec<(&'static str, String)> {
            events
                .iter()
                .map(|event| (event.kind, event.subject.clone()))
                .collect()
        };
        let began = [("client_class.undefined", "shop@r1".to_owned())];
        let ended = [("client_class.resolved", "shop@r1".to_owned())];

        assert_eq!(watch.observe(&store, &node), []);

        let events = watch.observe(&store, &[]);
        assert_eq!(kinds(&events), began);
        assert!(
            events[0]
                .message
                .starts_with("client class search-bot is named by group verified and the requests"),
            "{events:?}"
        );
        assert!(events[0].message.ends_with(
            "so the group takes no requests for it and the rule applies to no request for it"
        ));
        assert_eq!(watch.observe(&store, &[]), []);

        // A daemon that starts again knows of it, and of its end.

        let mut watch = UndefinedWatch::default();
        assert_eq!(watch.observe(&store, &[]), []);
        assert_eq!(kinds(&watch.observe(&store, &node)), ended);

        // A release that no longer takes requests ends it too, and one
        // that a route gives a share takes them.

        assert_eq!(kinds(&watch.observe(&store, &[])), began);
        store
            .create_release("shop", "r2", &crate::store::tests::spec())
            .unwrap();
        store.set_app_releases("shop", Some("r2"), None).unwrap();
        assert_eq!(kinds(&watch.observe(&store, &[])), ended);

        let route = |share: u32| -> muru_config::Route {
            toml::from_str(&format!(
                "host = 'site'\napp = 'shop'\ntraffic = {{ split = {{ r1 = {share} }} }}"
            ))
            .unwrap()
        };
        store.put_route(&route(0)).unwrap();
        assert_eq!(watch.observe(&store, &[]), []);
        store.put_route(&route(10)).unwrap();
        assert_eq!(kinds(&watch.observe(&store, &[])), began);

        // A planned promotion counts as made.

        store.put_route(&route(0)).unwrap();
        let promoted = Change {
            action: Action::Promote {
                app: "shop".to_owned(),
                id: "r1".to_owned(),
            },
            detail: String::new(),
        };
        let taking = |changes: &[Change]| -> Vec<String> {
            taking_requests(&store, changes)
                .into_iter()
                .map(|release| release.id)
                .collect()
        };
        assert_eq!(taking(&[]), ["r2"]);
        assert_eq!(taking(&[promoted]), ["r1"]);
    }

    #[test]
    fn list_files_are_read_and_read_again_when_they_change() {
        let directory = tempfile::tempdir().unwrap();
        let list = directory.path().join("ai.txt");
        std::fs::write(&list, "# AI crawlers\nGPTBot\n\n  ClaudeBot  \n").unwrap();
        let classes = vec![ClientClass {
            name: "ai-crawler".to_owned(),
            user_agent: vec!["CCBot".to_owned()],
            user_agent_list: Some("ai.txt".to_owned()),
            ..ClientClass::default()
        }];
        let mut policies =
            ClientPolicies::resolve(&classes, &BTreeMap::new(), directory.path()).unwrap();
        assert_eq!(
            policies.classes_message[0].user_agents,
            vec!["CCBot", "GPTBot", "ClaudeBot"]
        );
        assert!(policies.refresh().unwrap().is_empty());

        // A modification time that differs is a change, whichever way.

        std::fs::write(&list, "Bytespider\n").unwrap();
        let earlier = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&list)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        assert_eq!(policies.refresh().unwrap(), vec![list]);
        assert_eq!(
            policies.classes_message[0].user_agents,
            vec!["CCBot", "Bytespider"]
        );
    }

    #[test]
    fn an_input_from_an_empty_list_matches_nothing() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("ja4.txt"), "# none yet\n").unwrap();
        std::fs::write(directory.path().join("ai.txt"), "GPTBot\n").unwrap();
        let classes = vec![
            ClientClass {
                name: "fingerprinted".to_owned(),
                ja4_list: Some("ja4.txt".to_owned()),
                ..ClientClass::default()
            },
            ClientClass {
                name: "ai-crawler".to_owned(),
                user_agent_list: Some("ai.txt".to_owned()),
                ..ClientClass::default()
            },
        ];
        let policies =
            ClientPolicies::resolve(&classes, &BTreeMap::new(), directory.path()).unwrap();
        assert!(policies.classes_message[0].empty_list);
        assert!(!policies.classes_message[1].empty_list);
    }

    #[test]
    fn a_missing_list_or_bad_address_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let missing = vec![ClientClass {
            name: "partner".to_owned(),
            address_list: Some("partners.txt".to_owned()),
            ..ClientClass::default()
        }];
        let error =
            ClientPolicies::resolve(&missing, &BTreeMap::new(), directory.path()).unwrap_err();
        assert!(error.contains("partners.txt"), "{error}");

        let bad = vec![ClientClass {
            name: "partner".to_owned(),
            addresses: vec!["300.1.1.1/8".to_owned()],
            ..ClientClass::default()
        }];
        assert!(ClientPolicies::resolve(&bad, &BTreeMap::new(), directory.path()).is_err());
    }

    #[test]
    fn a_limit_beginning_to_refuse_is_noticed_once_until_it_has_been_quiet() {
        let sample = |action: &str, value: f64| muru_edge::metrics::Sample {
            name: "muru_rate_limited_total".to_owned(),
            labels: vec![
                ("limit".to_owned(), "crawlers".to_owned()),
                ("client_class".to_owned(), "ai-crawler".to_owned()),
                ("action".to_owned(), action.to_owned()),
            ],
            value,
        };
        let mut enforcement = Enforcement::default();
        let start = Instant::now();

        assert!(
            enforcement
                .observe(&[sample("logged", 5.0)], start)
                .is_empty()
        );
        assert_eq!(
            enforcement.observe(&[sample("rejected", 3.0)], start),
            vec![("crawlers".to_owned(), 3.0)]
        );
        assert!(
            enforcement
                .observe(&[sample("rejected", 9.0)], start + Duration::from_secs(1))
                .is_empty()
        );
        assert!(
            enforcement
                .observe(&[sample("rejected", 9.0)], start + Duration::from_secs(120))
                .is_empty()
        );
        assert_eq!(
            enforcement.observe(
                &[sample("rejected", 10.0)],
                start + Duration::from_secs(121)
            ),
            vec![("crawlers".to_owned(), 1.0)]
        );
    }
}
