//! The request filters of a node (design specification section 11.2, ADR
//! 0148): where each is defined, and what names one. A name that nothing
//! defines is a warning and an event, never a refusal, and what is said
//! of it comes from here, whichever command or file caused it. The edge
//! resolves the same names by the same code, for the requests.

use std::collections::{BTreeMap, BTreeSet};

use muru_common::filters::{
    Asks, Defined, Filter, Level, Levels, Listed, Missing, Own, PathOf, Reach, Set,
};
use muru_config::RequestFilter;
use muru_proto::admin::v1 as pb;

use crate::config::{Action, Change};
use crate::store::Store;

/// What the daemon's own file says of request filters: those it defines,
/// and the lists of its `[logs]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct File {
    /// The `[[request_filter]]` tables.
    pub filters: Vec<Filter>,
    /// The access log's lists.
    pub logs: muru_edge::access::Node,
}

impl File {
    /// What a plan of its reload is asked with.
    pub fn to_message(&self) -> pb::FileFilters {
        pb::FileFilters {
            filters: self.filters.iter().map(Filter::to_toml).collect(),
            access_log: Listed::texts(&self.logs.include),
            access_log_exclude: Listed::texts(&self.logs.exclude),
        }
    }

    /// The file as a plan of its reload is asked for.
    pub fn from_message(message: &pb::FileFilters) -> Self {
        let filters: Vec<RequestFilter> = message
            .filters
            .iter()
            .filter_map(|text| toml::from_str(text).ok())
            .collect();
        let listed =
            |texts: &[String]| muru_edge::access::listed(texts, Reach::Operator, PathOf::Client);

        Self {
            filters: read(&filters, Level::Operator),
            logs: muru_edge::access::Node {
                include: listed(&message.access_log),
                exclude: listed(&message.access_log_exclude),
                ..Default::default()
            },
        }
    }
}

/// A list of request filters where it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// What it is called in a message: `[logs] access_log`.
    pub what: String,
    /// The subject of an event about it, when no release is.
    pub subject: String,
    /// The application whose requests it chooses among; none for the
    /// node's and a virtual host's.
    pub app: Option<String>,
    /// It says which requests are written, and not which are left out.
    pub include: bool,
    /// Its entries.
    pub entries: Vec<Listed>,
}

/// What is wrong with a name, in one place, for one release or the node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What the name is looked up for: `APP@RELEASE`, `host NAME` or
    /// `daemon`.
    pub subject: String,
    /// What has the name: `[logs] access_log`, `request filter noise`.
    pub what: String,
    /// The name, or the names of a circle.
    pub name: String,
    /// The warning, whole.
    pub line: String,
    /// It is of the daemon's own file.
    pub of_file: bool,
}

impl Problem {
    /// What tells one from another: where it is and the name.
    fn key(&self) -> (&str, &str, &str) {
        (&self.subject, &self.what, &self.name)
    }
}

/// Every request filter defined, and every list that names one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// The definitions, by level.
    pub levels: Levels,
    /// The lists.
    pub places: Vec<Place>,
    /// The filters of the node that the daemon's file defines.
    file: BTreeSet<String>,
    /// They are those of a run or a serve, whose one application is not
    /// named in what is said of them.
    of_run: bool,
}

/// The request filters of one level, for what is said when one takes the
/// place of another.
#[derive(Debug, Clone)]
pub struct Defines {
    /// The filters.
    pub filters: Vec<Filter>,
    /// One of them as the subject of a line: `the project's definition`.
    pub definition: String,
    /// The level as what replaced another's: `the project`.
    pub by: String,
}

/// A filter whose name a level above it has too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    /// Its name.
    name: String,
    /// It as the subject of a line: `the project's definition`.
    definition: String,
    /// What it is replaced by.
    by: String,
}

impl Replaced {
    /// The line that says so. `of` follows the filter's name: ` of shop`
    /// under a daemon, nothing where one application runs.
    pub fn line(&self, of: &str) -> String {
        format!(
            "request filter {}{of}: {} is replaced by {}",
            self.name, self.definition, self.by
        )
    }
}

/// The filters of `levels`, the outermost first, whose name a level
/// above theirs has too.
pub fn replaced(levels: &[Defines]) -> Vec<Replaced> {
    let mut taken: BTreeMap<&str, &str> = BTreeMap::new();
    let mut found = Vec::new();

    for level in levels {
        for filter in &level.filters {
            if let Some(by) = taken.get(filter.name.as_str()) {
                found.push(Replaced {
                    name: filter.name.clone(),
                    definition: level.definition.clone(),
                    by: (*by).to_owned(),
                });
            }
        }

        for filter in &level.filters {
            taken.entry(&filter.name).or_insert(&level.by);
        }
    }

    found
}

/// The subject of what is wrong with the node's own filters and lists.
const NODE: &str = "daemon";

/// The node's filters: the file's, then those of applied files less any
/// whose name the file has too, with planned `changes` made.
pub fn of_node(file: &[Filter], store: &Store, changes: &[Change]) -> Vec<Filter> {
    let mut applied: BTreeMap<String, RequestFilter> = store
        .request_filters()
        .unwrap_or_default()
        .into_iter()
        .map(|filter| (filter.name.clone(), filter))
        .collect();

    for change in changes {
        match &change.action {
            Action::PutRequestFilter { filter, .. } => {
                applied.insert(filter.name.clone(), (**filter).clone());
            }
            Action::RemoveRequestFilter { name } => {
                applied.remove(name);
            }
            _ => {}
        }
    }

    for filter in file {
        applied.remove(&filter.name);
    }

    let applied: Vec<RequestFilter> = applied.into_values().collect();
    file.iter()
        .cloned()
        .chain(read(&applied, Level::Operator))
        .collect()
}

/// Filters that were checked where they were written. One that no longer
/// reads, as after a change of version, is left out with a line in the
/// log, and its name is then one that nothing defines.
pub fn read(filters: &[RequestFilter], level: Level) -> Vec<Filter> {
    filters
        .iter()
        .filter_map(|filter| {
            muru_config::read_request_filter(filter, level)
                .map_err(|error| tracing::warn!("{error}; the filter is left out"))
                .ok()
        })
        .collect()
}

/// The two lists of one level's access log settings as places.
pub fn places(
    table: &str,
    subject: &str,
    app: Option<&str>,
    include: &[Listed],
    exclude: &[Listed],
) -> Vec<Place> {
    let place = |key: &str, is_include: bool, entries: &[Listed]| Place {
        what: if table.is_empty() {
            key.to_owned()
        } else {
            format!("{table} {key}")
        },
        subject: subject.to_owned(),
        app: app.map(str::to_owned),
        include: is_include,
        entries: entries.to_vec(),
    };

    [
        place("access_log", true, include),
        place("access_log_exclude", false, exclude),
    ]
    .into_iter()
    .filter(|place| !place.entries.is_empty())
    .collect()
}

impl Filters {
    /// What a node that runs with the file `file` defines and names, with
    /// planned `changes` made: its own filters and lists, its virtual
    /// hosts' lists, and those of the applications for each release that
    /// takes requests.
    pub fn on_node(file: &File, store: &Store, changes: &[Change]) -> Self {
        let mut filters = Self::of_file(file);
        filters.levels.node = of_node(&file.filters, store, changes);

        for (name, host) in hosts(store, changes) {
            let choice = crate::model::AccessLogSpec::from_host(&host).of_host();
            filters.places.extend(places(
                &format!("[host.{name}]"),
                &format!("host {name}"),
                None,
                &choice.include,
                &choice.exclude,
            ));
        }

        for release in crate::clients::taking(store, changes) {
            filters.add(&release.app, &release.id, &release.spec);
        }

        filters
    }

    /// What the daemon's file defines and names by itself.
    pub fn of_file(file: &File) -> Self {
        Self {
            file: file
                .filters
                .iter()
                .map(|filter| filter.name.clone())
                .collect(),
            levels: Levels {
                node: file.filters.clone(),
                apps: BTreeMap::new(),
            },
            places: places("[logs]", NODE, None, &file.logs.include, &file.logs.exclude),
            of_run: false,
        }
    }

    /// What a run or a serve of the application `app` defines and names:
    /// the `levels`, with each release of the run that serves, and the
    /// access log's lists.
    pub fn of_run(app: &str, levels: Levels, include: &[Listed], exclude: &[Listed]) -> Self {
        Self {
            levels,
            places: places("", app, Some(app), include, exclude),
            file: BTreeSet::new(),
            of_run: true,
        }
    }

    /// Add a release of `app` that takes requests, or will.
    pub fn add(&mut self, app: &crate::model::App, id: &str, spec: &crate::model::ReleaseSpec) {
        self.levels
            .apps
            .entry(app.name.clone())
            .or_default()
            .insert(
                id.to_owned(),
                Own {
                    application: read(&app.settings.request_filters, Level::Application),
                    project: read(&spec.request_filters, Level::Project),
                },
            );

        // The application's lists are the same for each of its releases.

        self.places
            .retain(|place| place.app.as_deref() != Some(app.name.as_str()));

        let choice = app.access_log.of_app();
        self.places.extend(places(
            &format!("[app.{}]", app.name),
            &app.name,
            Some(&app.name),
            &choice.include,
            &choice.exclude,
        ));
    }

    /// The filters in force.
    pub fn defined(&self) -> Defined {
        Defined::new(&self.levels)
    }

    /// Why the node's own filters cannot stand: a circle of names among
    /// them.
    pub fn node_circle(&self) -> Option<String> {
        let set = Set::new(&[(Level::Operator, &self.levels.node)]);
        let circle = set.circular();

        (!circle.is_empty()).then(|| {
            format!(
                "the request filters {} name each other in a circle",
                circle.join(", ")
            )
        })
    }

    /// Everything that is wrong with a name.
    pub fn problems(&self) -> Vec<Problem> {
        let defined = self.defined();
        let mut problems = Vec::new();

        for place in &self.places {
            match &place.app {
                None => {
                    let set = defined.of_node();
                    let found = self.of_place(place, set, None);
                    problems.extend(found);
                }
                Some(app) => {
                    for (release, set) in defined.releases(app) {
                        let of = format!("{app}@{release}");
                        problems.extend(self.of_place(place, set, Some(&of)));
                    }
                }
            }
        }

        problems.extend(self.of_definitions(defined.of_node(), None));

        for (app, release, set) in defined.every() {
            if !std::sync::Arc::ptr_eq(set, defined.of_node()) {
                problems.extend(self.of_definitions(set, Some(&format!("{app}@{release}"))));
            }
        }

        problems
    }

    /// The names in a list that `set`, the filters of the release `of`,
    /// does not have. What a filter it names asks for itself is said of
    /// the filter.
    fn of_place(&self, place: &Place, set: &Set, of: Option<&str>) -> Vec<Problem> {
        let list = set.list(&place.entries);
        let said = of.filter(|_| !self.of_run);

        let missing: Vec<&Missing> = list
            .missing
            .iter()
            .filter(|missing| missing.names == [missing.entry.as_str()])
            .collect();

        // A list of which nothing is left takes no request at all.

        let nothing = if place.include && missing.len() == place.entries.len() {
            match said {
                Some(of) => format!(", and the log writes none of the requests of {of}"),
                None => ", and by this list the log writes nothing".to_owned(),
            }
        } else {
            String::new()
        };

        missing
            .into_iter()
            .map(|missing| {
                // A filter of an application's own is no use to the node.

                let elsewhere = match of {
                    None => self.only_by(&missing.entry),
                    Some(_) => String::new(),
                };

                let reach = place
                    .entries
                    .iter()
                    .find(|listed| listed.entry.text == missing.entry)
                    .map_or(Reach::Operator, |listed| listed.reach);

                Problem {
                    subject: of.map_or_else(|| place.subject.clone(), str::to_owned),
                    what: place.what.clone(),
                    name: missing.entry.clone(),
                    line: format!(
                        "{} {}{nothing}{elsewhere}{}; the filters are {}",
                        place.what,
                        missing.describe(said),
                        outside(set, &missing.entry, reach),
                        set.names(reach).join(", ")
                    ),
                    of_file: place.subject == NODE,
                }
            })
            .collect()
    }

    /// What is wrong with the definitions of a set: a name that nothing
    /// defines, and a circle of names. Those of a release's set that are
    /// the node's are said of the node.
    fn of_definitions(&self, set: &Set, of: Option<&str>) -> Vec<Problem> {
        let own = |name: &str| {
            set.filters().any(|filter| {
                filter.filter.name == name && (of.is_none() || filter.level != Level::Operator)
            })
        };

        let subject = of.map_or_else(|| NODE.to_owned(), str::to_owned);
        let said = of.filter(|_| !self.of_run);
        let mut problems = Vec::new();

        for (name, missing) in set.missing() {
            if !own(name) {
                continue;
            }

            let elsewhere = match of {
                None => self.only_by(&missing.entry),
                Some(_) => {
                    let reach = set
                        .filters()
                        .find(|filter| filter.filter.name == name)
                        .map_or(Reach::Operator, |filter| filter.level.reach());

                    outside(set, &missing.entry, reach).to_owned()
                }
            };

            problems.push(Problem {
                subject: subject.clone(),
                what: format!("request filter {name}"),
                name: missing.entry.clone(),
                line: format!(
                    "request filter {name} {}{elsewhere}",
                    missing.describe(said)
                ),
                of_file: of.is_none() && self.file.contains(name),
            });
        }

        let circle: Vec<&str> = set
            .circular()
            .into_iter()
            .filter(|name| own(name))
            .collect();

        if !circle.is_empty() {
            let names = circle.join(", ");
            let of_release = said.map(|of| format!(" of {of}")).unwrap_or_default();

            problems.push(Problem {
                subject,
                what: "a circle of names".to_owned(),
                line: format!(
                    "the request filters {names}{of_release} name each other in a circle, so \
                     they match no request"
                ),
                of_file: of.is_none() && circle.iter().any(|name| self.file.contains(*name)),
                name: names,
            });
        }

        problems
    }

    /// The applications that define `name` for their own requests, as
    /// the end of a warning about a name the node does not define.
    fn only_by(&self, name: &str) -> String {
        let apps: Vec<&str> = self
            .levels
            .apps
            .iter()
            .filter(|(_, releases)| {
                releases.values().any(|own| {
                    own.application
                        .iter()
                        .chain(&own.project)
                        .any(|filter| filter.name == name)
                })
            })
            .map(|(app, _)| app.as_str())
            .collect();

        match apps.as_slice() {
            [] => String::new(),
            [one] => format!("; {one} defines it for its own requests alone"),
            [rest @ .., last] => format!(
                "; {} and {last} define it for their own requests alone",
                rest.join(", ")
            ),
        }
    }

    /// What is wrong that was not wrong `before`, as warnings, and with
    /// `file` whatever is wrong in the daemon's own file.
    pub fn warnings(&self, before: &Self, file: bool) -> Vec<String> {
        let were = before.problems();

        self.problems()
            .into_iter()
            .filter(|problem| {
                (file && problem.of_file) || !were.iter().any(|was| was.key() == problem.key())
            })
            .map(|problem| problem.line)
            .collect()
    }

    /// The filters of the release `id` of `app` that a level above
    /// theirs replaces, and with them those of each level that stand.
    fn levels_of(&self, app: &str, id: &str) -> Vec<Defines> {
        let own = self
            .levels
            .apps
            .get(app)
            .and_then(|releases| releases.get(id))
            .cloned()
            .unwrap_or_default();

        vec![
            Defines {
                filters: self.levels.node.clone(),
                definition: "the node's definition".to_owned(),
                by: "the node's request filter of that name".to_owned(),
            },
            Defines {
                filters: own.application,
                definition: format!("the definition of [[app.{app}.request_filter]]"),
                by: format!("[[app.{app}.request_filter]]"),
            },
            Defines {
                filters: own.project,
                definition: "the project's definition".to_owned(),
                by: "the project".to_owned(),
            },
        ]
    }

    /// A line for each filter of the release `id` of `app` that a level
    /// above its own replaces.
    pub fn replaced_for(&self, app: &str, id: &str) -> Vec<String> {
        replaced(&self.levels_of(app, id))
            .iter()
            .map(|replaced| replaced.line(&format!(" of {app}")))
            .collect()
    }

    /// A line for each filter that is defined for the release `id` of
    /// `app` itself and stands, with the level that defines it.
    pub fn defined_for(&self, app: &str, id: &str) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut lines = Vec::new();

        for (index, level) in self.levels_of(app, id).into_iter().enumerate() {
            for filter in level.filters {
                if seen.insert(filter.name.clone()) && index > 0 {
                    lines.push(format!(
                        "request filter {} of {app}: defined by {}",
                        filter.name, level.by
                    ));
                }
            }
        }

        lines
    }

    /// What going from the filters `before` to these does to the
    /// definitions of the applications that take requests: each that is
    /// replaced now, and each that is in force again.
    pub fn notes(&self, before: &Self) -> Vec<String> {
        let mut notes: Vec<String> = Vec::new();
        let mut note = |line: String| {
            if !notes.contains(&line) {
                notes.push(line);
            }
        };

        for (app, releases) in &self.levels.apps {
            for id in releases.keys() {
                let of = format!(" of {app}");
                let levels = self.levels_of(app, id);
                let were = replaced(&before.levels_of(app, id));
                let now = replaced(&levels);

                for replaced in now.iter().filter(|replaced| !were.contains(replaced)) {
                    note(replaced.line(&of));
                }

                // One that a level above no longer replaces, and that is
                // still there.

                for was in &were {
                    let stands = levels.iter().any(|level| {
                        level.definition == was.definition
                            && level.filters.iter().any(|filter| filter.name == was.name)
                    });

                    if stands
                        && !now.iter().any(|replaced| {
                            replaced.name == was.name && replaced.definition == was.definition
                        })
                    {
                        note(format!(
                            "request filter {}{of}: {} is in force again, as {} is gone",
                            was.name, was.definition, was.by
                        ));
                    }
                }
            }
        }

        notes
    }

    /// The warnings for one release.
    pub fn warnings_for(&self, app: &str, id: &str) -> Vec<String> {
        let of = format!("{app}@{id}");

        self.problems()
            .into_iter()
            .filter(|problem| problem.subject == of)
            .map(|problem| problem.line)
            .collect()
    }

    /// The filters and the lists as `muructl filters` shows them: those
    /// of the application `app`, with the node's its lists may name, or
    /// with none given every one.
    pub fn listed(&self, app: &str) -> pb::ListRequestFiltersResponse {
        let defined = self.defined();

        // Each set of filters, with the release it is for.

        let mut sets: Vec<(Option<String>, &Set)> = vec![(None, defined.of_node())];

        for (of, release, set) in defined.every() {
            if (app.is_empty() || app == of) && !std::sync::Arc::ptr_eq(set, defined.of_node()) {
                sets.push((Some(format!("{of}@{release}")), set));
            }
        }

        let mut filters: Vec<pb::RequestFilter> = Vec::new();

        for (release, set) in &sets {
            for listed in set.filters() {
                if release.is_some() && matches!(listed.level, Level::Operator | Level::Builtin) {
                    continue;
                }

                let filter = pb::RequestFilter {
                    name: listed.filter.name.clone(),
                    level: level(listed.level).to_owned(),
                    releases: release.iter().cloned().collect(),
                    definition: listed.filter.describe(),
                    path: match listed.path_of {
                        PathOf::Client => "client",
                        PathOf::Application => "application",
                    }
                    .to_owned(),
                    used_by: Vec::new(),
                    circular: listed.circular,
                };

                // Two releases that define it alike are one line.

                let of_app = |releases: &[String]| {
                    releases
                        .first()
                        .and_then(|release| release.split('@').next())
                        .map(str::to_owned)
                };

                let alike = filters.iter_mut().find(|earlier| {
                    earlier.name == filter.name
                        && earlier.level == filter.level
                        && earlier.definition == filter.definition
                        && of_app(&earlier.releases) == of_app(&filter.releases)
                });

                match alike {
                    Some(earlier) => earlier.releases.extend(filter.releases),
                    None => filters.push(filter),
                }
            }
        }

        // What names each: the lists, and the filters themselves.

        let mut lists = Vec::new();

        for place in &self.places {
            if !app.is_empty() && place.app.as_deref().is_some_and(|of| of != app) {
                continue;
            }

            let judged: Vec<(Option<String>, &Set)> = match &place.app {
                None => vec![(None, &**defined.of_node())],
                Some(app) => defined
                    .releases(app)
                    .map(|(release, set)| (Some(format!("{app}@{release}")), &**set))
                    .collect(),
            };

            lists.push(pb::RequestFilterList {
                what: place.what.clone(),
                entries: Listed::texts(&place.entries),
                undefined: judged
                    .iter()
                    .flat_map(|(of, set)| self.of_place(place, set, of.as_deref()))
                    .map(|problem| problem.line)
                    .collect(),
            });

            for (of, set) in &judged {
                for name in named(&place.entries) {
                    use_of(&mut filters, name, set, of.as_deref(), &place.what);
                }
            }
        }

        for (of, set) in &sets {
            for listed in set.filters() {
                if listed.level == Level::Builtin
                    || (of.is_some() && listed.level == Level::Operator)
                {
                    continue;
                }

                let filter = listed.filter;
                let entries: Vec<_> = [&filter.any_of, &filter.all_of, &filter.none_of]
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect();

                if entries.is_empty() {
                    continue;
                }

                let what = format!("request filter {}", filter.name);
                let listed = Listed::all(entries, listed.level.reach(), listed.path_of);

                for name in named(&listed) {
                    use_of(&mut filters, name, set, of.as_deref(), &what);
                }

                if lists
                    .iter()
                    .any(|list: &pb::RequestFilterList| list.what == what)
                {
                    continue;
                }

                lists.push(pb::RequestFilterList {
                    entries: Listed::texts(&listed),
                    undefined: self
                        .of_definitions(set, of.as_deref())
                        .into_iter()
                        .filter(|problem| {
                            problem.what == what
                                || (problem.what == "a circle of names"
                                    && problem.name.split(", ").any(|name| name == filter.name))
                        })
                        .map(|problem| problem.line)
                        .collect(),
                    what,
                });
            }
        }

        pb::ListRequestFiltersResponse { filters, lists }
    }
}

/// The end of a warning about a name that a project's files give and
/// only a level above the project defines, `reach` being what the name
/// may mean.
fn outside(set: &Set, name: &str, reach: Reach) -> &'static str {
    if reach == Reach::Project && set.names(Reach::Every).contains(&name) {
        "; it is defined outside the project, whose files name the project's filters and Muru's \
         alone"
    } else {
        ""
    }
}

/// A level as `muructl filters` names it.
fn level(level: Level) -> &'static str {
    match level {
        Level::Operator => "node",
        Level::Application => "application",
        Level::Project => "project",
        Level::Builtin => "muru",
    }
}

/// The filters a list names; `slow:500ms` is a use of `slow`, and
/// `http-errors:5xx` one of `http-errors`.
fn named(entries: &[Listed]) -> Vec<(&str, Reach)> {
    entries
        .iter()
        .filter_map(|listed| match &listed.entry.asks {
            Asks::Named(name) => Some((name.as_str(), listed.reach)),
            Asks::Slow(_) => Some(("slow", listed.reach)),
            Asks::HttpErrors(_) => Some(("http-errors", listed.reach)),
            _ => None,
        })
        .collect()
}

/// Note that `what` uses the filter that `name` means in `set`.
fn use_of(
    filters: &mut [pb::RequestFilter],
    (name, reach): (&str, Reach),
    set: &Set,
    of: Option<&str>,
    what: &str,
) {
    if !set.names(reach).contains(&name) {
        return;
    }

    let Some(found) = set.filters().find(|filter| filter.filter.name == name) else {
        return;
    };

    let of_release = !matches!(found.level, Level::Operator | Level::Builtin);

    let filter = filters.iter_mut().find(|filter| {
        filter.name == name
            && filter.level == level(found.level)
            && (!of_release
                || of.is_some_and(|of| filter.releases.iter().any(|release| release == of)))
    });

    if let Some(filter) = filter
        && !filter.used_by.iter().any(|by| by == what)
    {
        filter.used_by.push(what.to_owned());
    }
}

/// The virtual hosts, with planned `changes` made.
fn hosts(store: &Store, changes: &[Change]) -> BTreeMap<String, muru_config::Host> {
    let mut hosts: BTreeMap<String, muru_config::Host> =
        store.hosts().unwrap_or_default().into_iter().collect();

    for change in changes {
        match &change.action {
            Action::PutHost { name, host, .. } => {
                hosts.insert(name.clone(), (**host).clone());
            }
            Action::RemoveHost { name } => {
                hosts.remove(name);
            }
            _ => {}
        }
    }

    hosts
}

/// The key under which the node remembers the names that nothing
/// defines.
const REMEMBERED: &str = "request_filter.undefined";

/// What is wrong with the names in use as it was when last looked at,
/// which the store remembers, so that a daemon that starts again says
/// nothing of what was there before.
#[derive(Debug, Default)]
pub struct Watch {
    /// Each as the subject, what has the name and the name; none until
    /// the store has been read.
    seen: Option<BTreeSet<(String, String, String)>>,
}

/// A name that began or ceased to be one that nothing defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterEvent {
    /// The event's type.
    pub kind: &'static str,
    /// What the name was looked up for.
    pub subject: String,
    /// Its level.
    pub level: &'static str,
    /// What it says.
    pub message: String,
}

impl Watch {
    /// Look again: what began and what ended since the last look.
    pub fn observe(&mut self, store: &Store, filters: &Filters) -> Vec<FilterEvent> {
        let seen = self.seen.take().unwrap_or_else(|| {
            store
                .node_value(REMEMBERED)
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default()
        });
        let mut now = BTreeSet::new();
        let mut events = Vec::new();

        for problem in filters.problems() {
            let key = (
                problem.subject.clone(),
                problem.what.clone(),
                problem.name.clone(),
            );

            if !seen.contains(&key) {
                events.push(FilterEvent {
                    kind: "request_filter.undefined",
                    subject: problem.subject,
                    level: "warning",
                    message: problem.line,
                });
            }

            now.insert(key);
        }

        for (subject, what, name) in seen.difference(&now) {
            events.push(FilterEvent {
                kind: "request_filter.resolved",
                subject: subject.clone(),
                level: "info",
                message: format!("{what}: {name} is defined now, or is not asked for any more"),
            });
        }

        if now != seen
            && let Ok(text) = serde_json::to_string(&now)
            && let Err(error) = store.set_node_value(REMEMBERED, &text)
        {
            tracing::warn!(%error, "the request filters that nothing defines could not be recorded");
        }

        self.seen = Some(now);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(text: &str) -> RequestFilter {
        toml::from_str(text).expect("a filter")
    }

    fn file(filters: &[&str], include: &[&str], exclude: &[&str]) -> File {
        let texts =
            |texts: &[&str]| -> Vec<String> { texts.iter().map(|&text| text.to_owned()).collect() };

        File::from_message(&pb::FileFilters {
            filters: texts(filters),
            access_log: texts(include),
            access_log_exclude: texts(exclude),
        })
    }

    /// A store with the application `shop`, whose release `r1` takes
    /// requests and whose access log leaves out `noise`.
    fn shop_store() -> Store {
        let store = Store::in_memory().unwrap();
        store.ensure_app("shop").unwrap();
        store
            .create_release("shop", "r1", &crate::store::tests::spec())
            .unwrap();
        store.set_app_releases("shop", Some("r1"), None).unwrap();

        let table: muru_config::App = toml::from_str("access_log_exclude = ['noise']").unwrap();
        store
            .set_app_access_log("shop", &crate::model::AccessLogSpec::from_table(&table))
            .unwrap();
        store
    }

    fn lines(filters: &Filters) -> Vec<String> {
        filters
            .problems()
            .into_iter()
            .map(|problem| problem.line)
            .collect()
    }

    const PROBES: &str = "name = 'probes'\npaths = ['/healthz']";

    #[test]
    fn a_file_is_read_again_from_what_a_plan_is_asked_with() {
        let every = file(
            &[
                "name = 'every'\npaths = ['/a', '/b/*']\nexact = true\napp = ['shop', 'blog']\n\
                 match = { method = ['POST'], host = ['shop.example.com'], client_class = ['bots'] }\n\
                 virtual_host = 'main'\ngroup = 'api'\nstatus = ['4xx', 503, '500-502']\n\
                 slower_than = '1500ms'\nreason = 'queue_timeout'\n\
                 websocket_close = ['abnormal']\nany_of = ['slow:2s', 'http-errors:5xx', 'path:/x']\n\
                 all_of = 'probes'\nnone_of = 'errors'",
                PROBES,
            ],
            &["errors", "slow:200ms"],
            &["probes"],
        );

        assert_eq!(every.filters.len(), 2);
        assert_eq!(File::from_message(&every.to_message()), every);
    }

    #[test]
    fn a_name_is_judged_where_it_is_written_and_for_each_release() {
        let store = shop_store();

        // The node's list, and the application's for the release that
        // takes requests.

        let before = Filters::on_node(&file(&[], &[], &["probes"]), &store, &[]);
        assert_eq!(
            lines(&before),
            [
                "[logs] access_log_exclude names the request filter probes, which is not \
                 defined, so it matches no request; the filters are errors, http-errors, \
                 websocket-errors, slow",
                "[app.shop] access_log_exclude names the request filter noise, which shop@r1 \
                 does not define, so it matches no request of shop@r1; the filters are errors, \
                 http-errors, websocket-errors, slow",
            ]
        );
        assert_eq!(before.warnings_for("shop", "r1").len(), 1);

        // A list of which nothing is left writes nothing.

        let nothing = Filters::on_node(&file(&[], &["probes"], &[]), &store, &[]);
        assert!(
            lines(&nothing)[0]
                .contains("so it matches no request, and by this list the log writes nothing;"),
            "{:?}",
            lines(&nothing)
        );

        // An applied filter resolves one, and what it names itself is
        // said of it. Only what is new is a warning of the change.

        let put = Change {
            action: Action::PutRequestFilter {
                filter: Box::new(filter("name = 'noise'\nany_of = ['probes', 'static']")),
                new: true,
            },
            detail: String::new(),
        };
        let after = Filters::on_node(&file(&[], &[], &["probes"]), &store, &[put]);
        let new = after.warnings(&before, false);
        assert_eq!(
            new,
            [
                "request filter noise names the request filter probes, which is not defined, so \
                 it matches no request",
                "request filter noise names the request filter static, which is not defined, so \
                 it matches no request",
            ]
        );
        assert_eq!(after.warnings(&after, false), Vec::<String>::new());

        // What is wrong in the daemon's own file is said whenever it is
        // read.

        let again = after.warnings(&after, true);
        assert_eq!(again.len(), 1);
        assert!(again[0].starts_with("[logs] access_log_exclude names"));
    }

    #[test]
    fn each_release_has_its_projects_filters_under_the_ones_above() {
        let project = |texts: &[&str]| crate::model::ReleaseSpec {
            request_filters: texts.iter().map(|text| filter(text)).collect(),
            ..crate::store::tests::spec()
        };
        let store = shop_store();
        store
            .create_release(
                "shop",
                "r2",
                &project(&["name = 'noise'\npaths = ['/poll']", PROBES]),
            )
            .unwrap();
        store
            .set_app_releases("shop", Some("r1"), Some("r2"))
            .unwrap();

        // The application's list names what one of its releases defines
        // and the other does not.

        let nothing = file(&[], &[], &[]);
        let before = Filters::on_node(&nothing, &store, &[]);
        let spec = store.release("shop", "r2").unwrap().spec;
        let mut both = before.clone();
        both.add(&store.app("shop").unwrap(), "r2", &spec);
        assert_eq!(both.warnings_for("shop", "r1").len(), 1);
        assert_eq!(both.warnings_for("shop", "r2"), Vec::<String>::new());
        assert_eq!(
            both.defined_for("shop", "r2"),
            [
                "request filter noise of shop: defined by the project",
                "request filter probes of shop: defined by the project",
            ]
        );
        assert_eq!(both.defined_for("shop", "r1"), Vec::<String>::new());

        // The node's filter of a name takes the project's place, which a
        // change says once, and says again when it is gone.

        let node = Filters::on_node(&file(&[PROBES], &[], &[]), &store, &[]);
        let mut over = node.clone();
        over.add(&store.app("shop").unwrap(), "r2", &spec);
        let replaced = "request filter probes of shop: the project's definition is replaced by \
                        the node's request filter of that name";
        assert_eq!(over.replaced_for("shop", "r2"), [replaced]);
        assert_eq!(over.defined_for("shop", "r2").len(), 1);
        assert_eq!(over.notes(&both), [replaced]);
        assert_eq!(over.notes(&over), Vec::<String>::new());
        assert_eq!(
            both.notes(&over),
            [
                "request filter probes of shop: the project's definition is in force again, as \
                 the node's request filter of that name is gone"
            ]
        );

        // The application's own is between the two.

        let mut app = store.app("shop").unwrap();
        app.settings.request_filters = vec![filter("name = 'noise'\nstatus = 404")];
        let mut own = before;
        own.add(&app, "r2", &spec);
        assert_eq!(
            own.replaced_for("shop", "r2"),
            [
                "request filter noise of shop: the project's definition is replaced by \
                 [[app.shop.request_filter]]"
            ]
        );
        assert_eq!(
            own.defined_for("shop", "r2")[0],
            "request filter noise of shop: defined by [[app.shop.request_filter]]"
        );
    }

    #[test]
    fn a_circle_that_an_apply_would_make_is_found() {
        let store = shop_store();
        store
            .put_request_filter(&filter("name = 'noise'\nany_of = ['probes']"))
            .unwrap();

        let sound = Filters::on_node(&file(&[PROBES], &[], &[]), &store, &[]);
        assert_eq!((sound.node_circle(), lines(&sound)), (None, Vec::new()));

        let circle = Filters::on_node(
            &file(&["name = 'probes'\nnone_of = ['noise']"], &[], &[]),
            &store,
            &[],
        );
        assert_eq!(
            circle.node_circle().as_deref(),
            Some("the request filters probes, noise name each other in a circle")
        );
        assert_eq!(
            lines(&circle),
            [
                "the request filters probes, noise name each other in a circle, so they match no \
                 request"
            ]
        );
    }

    #[test]
    fn a_name_nothing_defines_is_an_event_when_it_begins_and_when_it_ends() {
        let store = shop_store();
        let lacking = Filters::on_node(&File::default(), &store, &[]);
        let has = Filters::on_node(
            &file(&["name = 'noise'\nstatus = 404"], &[], &[]),
            &store,
            &[],
        );
        let kinds = |events: Vec<FilterEvent>| -> Vec<(&'static str, String)> {
            events
                .into_iter()
                .map(|event| (event.kind, event.subject))
                .collect()
        };

        let mut watch = Watch::default();
        assert_eq!(watch.observe(&store, &has), []);
        assert_eq!(
            kinds(watch.observe(&store, &lacking)),
            [("request_filter.undefined", "shop@r1".to_owned())]
        );
        assert_eq!(watch.observe(&store, &lacking), []);

        // A daemon that starts again knows of it, and of its end.

        let mut watch = Watch::default();
        assert_eq!(watch.observe(&store, &lacking), []);
        assert_eq!(
            kinds(watch.observe(&store, &has)),
            [("request_filter.resolved", "shop@r1".to_owned())]
        );
    }

    #[test]
    fn the_listing_says_what_names_each_filter() {
        let store = shop_store();
        store
            .put_request_filter(&filter(
                "name = 'noise'\nany_of = ['probes', 'slow:5s', 'http-errors:5xx']",
            ))
            .unwrap();
        let listed =
            Filters::on_node(&file(&[PROBES], &["errors"], &["probes"]), &store, &[]).listed("");

        let of = |name: &str| {
            listed
                .filters
                .iter()
                .find(|filter| filter.name == name)
                .expect("listed")
        };
        let probes = of("probes");
        assert_eq!(probes.definition, "paths = ['/healthz']");
        assert_eq!(
            (probes.level.as_str(), probes.path.as_str()),
            ("node", "client")
        );
        assert_eq!(
            probes.used_by,
            ["[logs] access_log_exclude", "request filter noise"]
        );
        assert_eq!(of("noise").used_by, ["[app.shop] access_log_exclude"]);
        assert_eq!(of("slow").used_by, ["request filter noise"]);
        assert!(
            of("http-errors")
                .used_by
                .contains(&"request filter noise".to_owned())
        );
        assert_eq!(of("errors").level, "muru");
        assert!(of("http-errors").releases.is_empty());

        let lists: Vec<&str> = listed.lists.iter().map(|list| list.what.as_str()).collect();
        assert_eq!(
            lists,
            [
                "[logs] access_log",
                "[logs] access_log_exclude",
                "[app.shop] access_log_exclude",
                "request filter noise",
            ]
        );
        assert!(listed.lists.iter().all(|list| list.undefined.is_empty()));
    }

    #[test]
    fn a_runs_lists_name_what_their_file_may() {
        let project = Listed::all(
            muru_common::filters::parse_list(
                &["bots".to_owned()],
                muru_common::filters::Kind::Other,
            )
            .unwrap(),
            Reach::Project,
            PathOf::Application,
        );
        let releases = |own: Own| BTreeMap::from([("r1".to_owned(), own)]);
        let bots = read(&[filter("name = 'bots'\nstatus = 404")], Level::Application);
        let of = |application: Vec<Filter>, own: Vec<Filter>| {
            Filters::of_run(
                "shop",
                Levels {
                    node: Vec::new(),
                    apps: BTreeMap::from([(
                        "shop".to_owned(),
                        releases(Own {
                            application,
                            project: own,
                        }),
                    )]),
                },
                &[],
                &project,
            )
        };

        // A project's list is not whole by a filter from outside it, and
        // means that filter once the project has one of the name.

        assert_eq!(
            lines(&of(bots.clone(), Vec::new())),
            [
                "access_log_exclude names the request filter bots, which is not defined, so it \
                 matches no request; it is defined outside the project, whose files name the \
                 project's filters and Muru's alone; the filters are errors, http-errors, \
                 websocket-errors, slow"
            ]
        );
        assert_eq!(lines(&of(bots.clone(), bots.clone())), Vec::<String>::new());

        let level = |filters: Vec<Filter>, by: &str| Defines {
            filters,
            definition: format!("{by}'s definition"),
            by: by.to_owned(),
        };
        assert_eq!(
            replaced(&[level(bots.clone(), "the file"), level(bots, "the project")])
                .iter()
                .map(|replaced| replaced.line(""))
                .collect::<Vec<_>>(),
            ["request filter bots: the project's definition is replaced by the file"]
        );
    }
}
