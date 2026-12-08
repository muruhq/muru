//! The places Muru provides an application (design specification
//! sections 4.9, 8.7 and 13.8, issues 849 and 850, ADRs 0072 and 0073):
//! its data directory with the media and uploads parts, shared by every
//! release and kept when releases go, and each release's own directory
//! of built static files.
//!
//! Under the daemon the data directory is `STATE/data/APP` unless the
//! application's `[app.NAME]` table moves it, and the static directory
//! `STATE/static/APP/RELEASE`, made empty when the release is created and
//! removed with it. `muructl run` and `muructl serve` work out their own
//! locations and use the rest of this module as the daemon does: making
//! what is missing, checking what a release serves, and describing the
//! data directory for `muructl data show` and `muructl data check`.
//!
//! A release's named places are here too (issue 1030, ADR 0096): those
//! its project declares, bound by its application's table and the
//! daemon's machine-wide ones, resolved to directories for one start,
//! made where a place asks for it, and given to the release's processes
//! as `MURU_PLACE_NAME`.
//!
//! So are its named values (issue 1042, ADR 0099): a var may be built
//! from a place, so the two are resolved together for a start, by one
//! function for the daemon, `muructl run` and `muructl serve`
//! (`with_names`), and a template takes both from the result
//! (`Places::of`).

use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use muru_config::places::{Bindings, Create, DataDirs, Named, Provided};
use muru_proto::admin::v1 as pb;

use crate::model::ReleaseSpec;

/// The mode a data directory and its parts are made with.
pub const DATA_MODE: u32 = 0o700;
/// The mode of a release's static directory under a root daemon: its
/// user's, read by the edge's group, setgid so what is made in it keeps
/// that group.
pub const SHARED_STATIC_MODE: u32 = 0o2750;

/// The places a release is given, worked out for a start or for the
/// edge's snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Places {
    /// The application's data directory, when it has one.
    pub data: Option<DataDirs>,
    /// The release's directory of built static files, when it has one.
    pub static_dir: Option<PathBuf>,
    /// The user the media part must belong to, under a daemon whose
    /// applications run as users of their own, so a link in its place
    /// cannot lead the edge or a worker into another user's directory.
    pub owner: Option<u32>,
    /// The release's named places (issue 1030), resolved.
    pub named: BTreeMap<String, Named>,
    /// The release's named values (issue 1042), resolved against the
    /// places, as `vars::resolve` leaves them: what one names of its
    /// application is filled when it is read (`var_value`).
    pub vars: BTreeMap<String, String>,
    /// The application the release's templates are filled for (issue
    /// 1246), what `${app:NAME}` stands for in them; none where no
    /// application is known, as for a node's own service.
    pub app: Option<muru_config::templates::App>,
    /// Why the named places or the named values could not be resolved,
    /// when they could not: the release then has none, and does not
    /// start.
    pub unresolved: Option<String>,
}

/// A release's places and vars as its templates take them
/// (`templates::Names`), a relative place taken from its source.
pub struct Of<'a> {
    places: &'a Places,
    source: &'a Path,
}

impl muru_config::templates::Names for Of<'_> {
    fn place(&self, by: &str, reference: &str) -> Result<String, String> {
        self.places.env_value(self.source, by, reference)
    }

    fn var(&self, by: &str, name: &str) -> Result<String, String> {
        self.places.var_value(by, name)
    }

    fn app(&self, by: &str, name: &str) -> Result<String, String> {
        self.places
            .app
            .as_ref()
            .and_then(|app| app.value(name))
            .map(str::to_owned)
            .ok_or_else(|| muru_config::templates::no_app(by, name))
    }
}

impl Places {
    /// The places as `muru_config` resolves a `media:` or `static:`
    /// directory against them.
    pub fn provided(&self) -> Provided<'_> {
        Provided {
            data: self.data.as_ref(),
            static_dir: self.static_dir.as_deref(),
            named: Some(&self.named),
        }
    }

    /// The places with a release's named places resolved against them,
    /// or with why they could not be.
    pub fn with_named(mut self, named: Result<BTreeMap<String, Named>, String>) -> Self {
        match named {
            Ok(named) => self.named = named,
            Err(error) => self.unresolved = Some(error),
        }

        self
    }

    /// The places with a release's vars resolved against them, or with
    /// why they could not be.
    pub fn with_vars(mut self, vars: Result<BTreeMap<String, String>, String>) -> Self {
        match vars {
            Ok(vars) => self.vars = vars,
            Err(error) => {
                self.unresolved.get_or_insert(error);
            }
        }

        self
    }

    /// What the templates of a release whose source is `source` take
    /// their places and vars from.
    pub fn of<'a>(&'a self, source: &'a Path) -> Of<'a> {
        Of {
            places: self,
            source,
        }
    }

    /// The media part, the one part ever served.
    pub fn media(&self) -> Option<&Path> {
        self.data.as_ref().map(|dirs| dirs.media.as_path())
    }

    /// The variables naming them, which the release's processes are
    /// given.
    pub fn variables(&self) -> Vec<(String, String)> {
        let mut variables = self
            .data
            .as_ref()
            .map(DataDirs::variables)
            .unwrap_or_default();

        if let Some(dir) = &self.static_dir {
            variables.push((
                muru_config::places::STATIC_VARIABLE.to_owned(),
                dir.display().to_string(),
            ));
        }

        variables.extend(self.named.iter().map(|(name, place)| {
            (
                muru_config::places::place_variable(name),
                place.path.display().to_string(),
            )
        }));

        variables
    }

    /// The value of an `env` entry that names a place (issue 1030): the
    /// absolute path of the place, or of the directory in it.
    pub fn env_value(&self, source: &Path, variable: &str, place: &str) -> Result<String, String> {
        if let Some(error) = &self.unresolved {
            return Err(error.clone());
        }

        self.path(source, place)
            .map_err(|error| format!("env {variable}: {error}"))
    }

    /// The absolute path of a place, or of a directory in it, by its
    /// reference, or why it has none.
    pub fn path(&self, source: &Path, place: &str) -> Result<String, String> {
        muru_config::places::Place::parse_any(place, Some(source))
            .and_then(|place| place.resolve(source, &self.provided()))
            .map(|path| path.display().to_string())
    }

    /// The value of a var a template of `variable` names (issue 1042).
    pub fn var_value(&self, variable: &str, name: &str) -> Result<String, String> {
        if let Some(error) = &self.unresolved {
            return Err(error.clone());
        }

        let resolved = self
            .vars
            .get(name)
            .ok_or_else(|| format!("env {variable}: var {name:?} is not declared"))?;

        muru_config::vars::fill(name, resolved, self.app.as_ref())
            .map_err(|error| format!("env {variable}: {error}"))
    }

    /// The value of the var `name` as a listing shows it, `resolved`
    /// being what `vars` keeps of it: filled for the application, or
    /// as it is where a var names an application and none is known.
    pub fn var_shown(&self, name: &str, resolved: &str) -> String {
        muru_config::vars::fill(name, resolved, self.app.as_ref())
            .unwrap_or_else(|_| resolved.to_owned())
    }

    /// The places for the templates of `app` (issue 1246).
    pub fn for_app(mut self, app: muru_config::templates::App) -> Self {
        self.app = Some(app);
        self
    }

    /// The places for the templates of the release `release` of the
    /// application they are for already: what a run gives each release
    /// a reload starts.
    pub fn for_release(mut self, release: &str) -> Self {
        if let Some(app) = &mut self.app {
            release.clone_into(&mut app.release);
        }

        self
    }
}

/// Where a place with no directory is bound and a var with no value is
/// set, each given its name, as one way of running says it.
#[derive(Clone, Copy)]
pub struct How<'a> {
    /// Where a place is bound.
    pub place: &'a dyn Fn(&str) -> String,
    /// Where a var is set.
    pub var: &'a dyn Fn(&str) -> String,
}

/// The places with a release's named places and its vars resolved
/// against them (issues 1030 and 1042), or with why they could not be:
/// the one resolution for the daemon, `muructl run` and `muructl serve`.
/// The places come first, with those the vars in force name counted as
/// used, and then the vars, whose values may hold a place's path.
pub fn with_names(
    places: Places,
    source: &Path,
    named: &muru_config::places::Sources<'_>,
    vars: &muru_config::vars::Sources<'_>,
    how: How<'_>,
) -> Places {
    let of_vars = muru_config::vars::places(vars, how.var);

    let used: Vec<(String, String)> = named
        .used
        .iter()
        .cloned()
        .chain(
            of_vars
                .iter()
                .flatten()
                .filter(|(_, place)| muru_config::places::env_place_name(place).is_some())
                .cloned(),
        )
        .collect();

    // With the vars not resolved, the places they name are not known,
    // so a bound place is not called unused: the vars' own refusal says
    // what is wrong.

    let resolved = muru_config::places::resolve_named(
        &muru_config::places::Sources {
            used: &used,
            refuse_unused: named.refuse_unused && of_vars.is_ok(),
            ..*named
        },
        source,
        &places.provided(),
        how.place,
    );
    let places = places.with_named(resolved);

    if places.unresolved.is_some() {
        return places;
    }

    let values = of_vars.and_then(|_| {
        muru_config::vars::resolve(vars, &|_, place| places.path(source, place), how.var)
    });

    places.with_vars(values)
}

/// The places a release's settings refer to by name (issue 1030), each
/// with the setting that does: its file hint roots and its mounts', its
/// static entries, and the `env` values and the command lines of the
/// release, its services and its commands.
pub fn uses(spec: &ReleaseSpec) -> Vec<(String, String)> {
    names_used(spec, Family::Places)
}

/// The vars a release's templates refer to (issue 1042), each with the
/// setting that does: the `env` templates and the command lines of the
/// release, its services and its commands.
pub fn var_uses(spec: &ReleaseSpec) -> Vec<(String, String)> {
    names_used(spec, Family::Vars)
}

/// What says that `${app:revision}` is empty in a release's templates
/// (issue 1246): its `env` templates, its command lines or the values
/// of the vars it declares name the revision, and its metadata records
/// no commit. None otherwise.
pub fn revision_note(spec: &ReleaseSpec) -> Option<String> {
    if spec.metadata.contains_key("commit") {
        return None;
    }

    let declared = spec
        .vars
        .values()
        .filter_map(muru_config::vars::Declaration::default)
        .flat_map(muru_config::templates::app_in);

    names_used(spec, Family::App)
        .into_iter()
        .map(|(_, name)| name)
        .chain(declared)
        .any(|name| name == "revision")
        .then(|| {
            "the revision is unknown, so ${app:revision} is empty: the release records no \
             commit (deploy from a git checkout, or give --metadata commit=COMMIT)"
                .to_owned()
        })
}

/// Which kind of name a walk of a release's settings looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Places,
    Vars,
    /// What is named of the application (issue 1246).
    App,
}

impl Family {
    /// The names of the kind a text names when it is read as a
    /// template: for places, those that are no place Muru provides.
    fn in_text(self, text: &str) -> Vec<String> {
        match self {
            Family::Places => named_places(muru_config::templates::places_in(text)),
            Family::Vars => muru_config::templates::vars_in(text),
            Family::App => muru_config::templates::app_in(text),
        }
    }
}

/// The named places among the places a setting names, each written
/// `NAME` or `NAME:SUBDIR`.
fn named_places(places: Vec<String>) -> Vec<String> {
    places
        .iter()
        .filter_map(|place| muru_config::places::env_place_name(place))
        .map(str::to_owned)
        .collect()
}

/// The one walk of a release's settings for the names of a kind they
/// refer to: what only a place is named by (a root, a static entry),
/// then every `env` table and every command line, which name places and
/// vars alike.
fn names_used(spec: &ReleaseSpec, family: Family) -> Vec<(String, String)> {
    use muru_config::places::used_name;

    let mut uses = Vec::new();
    let mut add = |setting: String, names: Vec<String>| {
        uses.extend(names.into_iter().map(|name| (setting.clone(), name)));
    };
    let root = |root: &String| used_name(root).map(str::to_owned).into_iter().collect();

    if family == Family::Places {
        for entry in &spec.sendfile_roots {
            add("sendfile_roots".to_owned(), root(entry));
        }

        for mount in &spec.mounts {
            for entry in &mount.sendfile_roots {
                add(format!("mount {}: sendfile_roots", mount.name), root(entry));
            }
        }

        for entry in &spec.static_dirs {
            if let Some(crate::model::Within::Place(name)) = &entry.within {
                add(format!("static {}", entry.path), vec![name.clone()]);
            }
        }
    }

    let of_entry = |entry: &crate::model::EnvSpec| match family {
        Family::Places => named_places(entry.places()),
        Family::Vars => entry.vars(),
        Family::App => entry
            .template
            .as_deref()
            .map(muru_config::templates::app_in)
            .unwrap_or_default(),
    };
    let of_value = |value: &muru_config::EnvValue| match (family, value) {
        (Family::Places, _) => named_places(value.places()),
        (Family::Vars, _) => value.vars(),
        (Family::App, muru_config::EnvValue::Template(value)) => {
            muru_config::templates::app_in(&value.template)
        }
        (Family::App, _) => Vec::new(),
    };

    for entry in &spec.env {
        add(format!("env {}", entry.name), of_entry(entry));
    }

    // Issue 1039: a name an argument of a command line refers to is
    // used as one a variable's template refers to is.

    for (service, table) in &spec.services {
        for (variable, value) in &table.env {
            add(
                format!("service {service}: env {variable}"),
                of_value(value),
            );
        }

        for (key, _, text) in table.texts() {
            add(format!("service {service}: {key}"), family.in_text(text));
        }
    }

    for command in &spec.commands {
        for entry in &command.env {
            add(
                format!("command {}: env {}", command.name, entry.name),
                of_entry(entry),
            );
        }

        for argument in &command.run {
            add(
                format!("command {}: run", command.name),
                family.in_text(argument),
            );
        }
    }

    for argument in spec.http.iter().flat_map(|http| &http.command) {
        add("command".to_owned(), family.in_text(argument));
    }

    uses
}

/// An application's bindings as its record keeps them, each directory
/// absolute already or a place reference.
pub fn app_bindings(app: &crate::model::App) -> Result<Bindings, String> {
    let mut bound = Bindings::new();

    muru_config::places::bind(
        &mut bound,
        &app.places,
        Path::new("/"),
        &format!("[app.{}.places]", app.name),
        muru_config::places::Paths::Any,
    )?;

    Ok(bound)
}

/// An application's vars as its record keeps them (issue 1042).
pub fn app_vars(app: &crate::model::App) -> Result<muru_config::vars::Settings, String> {
    let mut set = muru_config::vars::Settings::new();
    muru_config::vars::set(&mut set, &app.vars, &format!("[app.{}.vars]", app.name))?;

    Ok(set)
}

/// Where an application's var is set under the daemon, as the refusal
/// of one with no value says it.
pub fn how_to_set(app: &str, var: &str) -> String {
    format!(
        "[app.{app}.vars] in a file muructl apply reads ({var} = \"VALUE\"), or [vars] in the \
         daemon's configuration file"
    )
}

/// What the daemon's own file gives every application: its
/// machine-wide places and vars.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    /// The `[places]` table.
    pub places: Bindings,
    /// The `[vars]` table (issue 1042).
    pub vars: muru_config::vars::Settings,
}

impl Shared {
    /// The machine-wide places and vars by themselves, for what belongs
    /// to no application: a node's own service, whose templates may name
    /// them alone.
    pub fn resolved(&self) -> Places {
        let places = Places {
            named: shared_named(&self.places),
            ..Places::default()
        };

        let vars = shared_vars(&self.vars, &places.named);

        places.with_vars(vars)
    }
}

/// The daemon's machine-wide vars resolved by themselves (issue 1042):
/// each refers to other machine-wide vars and to the machine-wide
/// places `named` alone, so that it has a value with no release. This is
/// what the daemon checks its own `[vars]` table with.
pub fn shared_vars(
    shared: &muru_config::vars::Settings,
    named: &BTreeMap<String, Named>,
) -> Result<BTreeMap<String, String>, String> {
    // A var of another table is said here in the table's own terms: no
    // project declares a machine-wide var.

    for (name, var) in shared {
        let other = muru_config::templates::vars_in(&var.value)
            .into_iter()
            .find(|other| !shared.contains_key(other));

        if let Some(other) = other {
            return Err(format!(
                "[vars] var {name}: ${{var:{other}}} names no var of this table; a machine-wide \
                 var refers to other machine-wide vars and to the daemon's [places] alone"
            ));
        }
    }

    let none = BTreeMap::new();
    let used: Vec<(String, String)> = shared
        .keys()
        .map(|name| ("[vars]".to_owned(), name.clone()))
        .collect();

    muru_config::vars::resolve(
        &muru_config::vars::Sources {
            declared: &none,
            bound: shared,
            shared: None,
            used: &used,
            refuse_unused: false,
        },
        &|_, reference| {
            let place = reference.trim_end_matches(':');

            named
                .get(place)
                .map(|place| place.path.display().to_string())
                .ok_or_else(|| {
                    format!(
                        "${{place:{place}}} names no place of the daemon's [places] table; a \
                         machine-wide var cannot refer to a place an application alone has"
                    )
                })
        },
        &|_| "the daemon's [vars] table".to_owned(),
    )
    .map_err(|error| format!("[vars] {error}"))
}

/// Where an application's place is bound under the daemon, as the
/// refusal of an unbound one says it.
pub fn how_to_bind(app: &str, place: &str) -> String {
    format!(
        "[app.{app}.places] in a file muructl apply reads ({place} = \"DIR\"), or [places] in \
         the daemon's configuration file"
    )
}

/// The daemon's machine-wide places as an upstream's roots may name
/// them (issue 1030): those whose value is a path, or a reference to
/// another of them. One that refers to a place an application alone has
/// is left out, and a root that names it is refused.
pub fn shared_named(shared: &Bindings) -> BTreeMap<String, Named> {
    let none = BTreeMap::new();
    let mut named = BTreeMap::new();

    for name in shared.keys() {
        let used = [("[places]".to_owned(), name.clone())];

        let resolved = muru_config::places::resolve_named(
            &muru_config::places::Sources {
                declared: &none,
                bound: shared,
                shared: None,
                used: &used,
                refuse_unused: false,
            },
            Path::new("/"),
            &Provided::default(),
            &|_| String::new(),
        );

        if let Ok(mut resolved) = resolved
            && let Some(place) = resolved.remove(name)
        {
            named.insert(name.clone(), place);
        }
    }

    named
}

/// Make the directory of each named place that asks for it and is
/// missing (issue 1030), and refuse a missing one that does not. `mode`
/// is set on each directory made, so the umask does not narrow it, and a
/// directory that is there is left as it is. With `owner`, a uid and gid
/// under a root daemon whose applications run as their own users, the
/// directories are made by `mkdir` and `chmod` run as that user: never
/// by the daemon as root, which a link the application left in a
/// directory it controls could lead to make a directory elsewhere.
pub fn make_named(
    named: &BTreeMap<String, Named>,
    owner: Option<(u32, u32)>,
) -> Result<(), String> {
    // A place inside another is made after it, whatever their names:
    // the shorter path first.

    let mut ordered: Vec<(&String, &Named)> = named.iter().collect();
    ordered.sort_by_key(|(_, place)| place.path.components().count());

    for (name, place) in ordered {
        if place.path.is_dir() {
            continue;
        }

        let missing = match place.create {
            Create::No => {
                return Err(format!(
                    "place {name}: the directory {} does not exist; make it, or set create on \
                     the place",
                    place.path.display()
                ));
            }
            Create::Dir => vec![place.path.clone()],
            Create::Parents => missing_directories(&place.path),
        };

        let failed = |error: String| {
            format!(
                "place {name}: making the directory {} failed: {error}",
                place.path.display()
            )
        };

        match owner {
            Some(owner) => make_as(&missing, place.mode, owner).map_err(failed)?,
            None => make_here(&missing, place.mode).map_err(|error| failed(error.to_string()))?,
        }
    }

    Ok(())
}

/// The directories on the way to `path` that are not there, the
/// outermost first, `path` itself last.
fn missing_directories(path: &Path) -> Vec<PathBuf> {
    let mut missing: Vec<PathBuf> = path
        .ancestors()
        .take_while(|ancestor| !ancestor.as_os_str().is_empty() && !ancestor.exists())
        .map(Path::to_path_buf)
        .collect();
    missing.reverse();
    missing
}

/// Make directories as this process, each with `mode` when one is given.
fn make_here(directories: &[PathBuf], mode: Option<u32>) -> std::io::Result<()> {
    for directory in directories {
        std::fs::create_dir(directory)?;

        if let Some(mode) = mode {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode))?;
        }
    }

    Ok(())
}

/// Make directories as another user, with `mkdir` and `chmod` run as
/// that user and group.
fn make_as(directories: &[PathBuf], mode: Option<u32>, owner: (u32, u32)) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;

    let run = |program: &str, first: Option<String>| {
        let mut command = std::process::Command::new(program);
        command
            .args(first)
            .arg("--")
            .args(directories)
            .uid(owner.0)
            .gid(owner.1)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());

        let output = command
            .output()
            .map_err(|error| format!("{program} could not be run: {error}"))?;

        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "as uid {}: {}",
                owner.0,
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    };

    run("/bin/mkdir", None)?;

    match mode {
        Some(mode) => run("/bin/chmod", Some(format!("{mode:o}"))),
        None => Ok(()),
    }
}

/// An application's data directory under the daemon by default.
pub fn default_data_dir(state: &Path, app: &str) -> PathBuf {
    state.join("data").join(app)
}

/// An application's data directory and its parts under the daemon: its
/// `[app.NAME]` table's, else `STATE/data/APP` with `media` and
/// `uploads` in it.
pub fn app_data(state: &Path, app: &crate::model::App) -> DataDirs {
    DataDirs::new(
        app.data_dir
            .as_deref()
            .map_or_else(|| default_data_dir(state, &app.name), PathBuf::from),
        app.media_dir.as_deref(),
        app.uploads_dir.as_deref(),
    )
}

/// A release's directory of built static files under the daemon.
pub fn static_dir(state: &Path, app: &str, id: &str) -> PathBuf {
    state.join("static").join(app).join(id)
}

/// Make each part of the data directory that is missing, data first,
/// with `mode` and given to `owner` (a uid and gid), and leave what is
/// there as it is, whoever owns it: ownership is the operator's once a
/// part exists. A part that is a symbolic link counts as there.
pub fn make_data(dirs: &DataDirs, owner: Option<(u32, u32)>, mode: u32) -> Result<(), String> {
    for (name, path) in dirs.parts() {
        if path.symlink_metadata().is_ok() {
            continue;
        }

        let failed = |error: std::io::Error| {
            format!(
                "making the {name} directory {} failed: {error}",
                path.display()
            )
        };

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }

        match std::fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(failed(error)),
        }

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(failed)?;

        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(path, Some(uid), Some(gid)).map_err(failed)?;
        }
    }

    Ok(())
}

/// Make a release's static directory, empty: whatever an earlier release
/// of the same name left there goes.
pub fn empty_static(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("emptying {} failed: {error}", dir.display())),
    }

    std::fs::create_dir_all(dir)
        .map_err(|error| format!("making {} failed: {error}", dir.display()))
}

/// Give a release's static directory to the release's user, with the
/// edge's group alone able to read it and setgid, so the files the
/// release's `collectstatic` writes keep the group, as the release's
/// socket directory is shared.
pub fn share_static(dir: &Path, owner: u32, edge_group: u32) -> std::io::Result<()> {
    std::os::unix::fs::chown(dir, Some(owner), Some(edge_group))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(SHARED_STATIC_MODE))
}

/// Check what a release would serve against its application's data
/// directory: the layout itself, every file hint root of every mount and
/// every static entry's directory, so only the media part is ever served.
pub fn check_release(spec: &ReleaseSpec, places: &Places) -> Result<(), String> {
    if let Some(error) = &places.unresolved {
        return Err(error.clone());
    }

    if let Some(dirs) = &places.data {
        dirs.check()?;
    }

    let provided = places.provided();
    let mounts = std::iter::once(("", &spec.sendfile_roots)).chain(
        spec.mounts
            .iter()
            .map(|mount| (mount.name.as_str(), &mount.sendfile_roots)),
    );

    for (mount, roots) in mounts {
        let label = if mount.is_empty() {
            "sendfile_roots".to_owned()
        } else {
            format!("mount {mount}: sendfile_roots")
        };

        for root in roots {
            // A root in a place the release does not have, media: with
            // no data directory, is nowhere and is left out; a root in a
            // named place says why it cannot be one.

            let path = match muru_config::resolve_root(root, &spec.source, &provided) {
                Ok((path, _)) => path,
                Err(error) if muru_config::places::used_name(root).is_some() => {
                    return Err(format!("{label}: {error}"));
                }
                Err(_) => continue,
            };

            if let Some(dirs) = &places.data {
                muru_config::places::check_served(&label, &path, dirs)?;
            }
        }
    }

    for entry in &spec.static_dirs {
        if let Some(dir) = entry.directory(&spec.source, places)
            && let Some(dirs) = &places.data
        {
            muru_config::places::check_served(&format!("static {}", entry.path), &dir, dirs)?;
        }
    }

    Ok(())
}

/// The places a release is given under the daemon: its application's
/// data directory as the application's table says now, the release's
/// own static directory, and its named places, resolved from what its
/// source declares, its application's bindings and the machine-wide
/// `shared` ones (issue 1030). `owner` is the user its media part must
/// belong to, under a root daemon.
pub fn release_places(
    state: &Path,
    store: &crate::store::Store,
    shared: &Shared,
    app: &str,
    id: &str,
    spec: &ReleaseSpec,
    owner: Option<u32>,
) -> Places {
    release_places_of(
        state,
        store.app(app).ok(),
        &crate::deployments::of_app(store, app),
        shared,
        app,
        id,
        spec,
        owner,
    )
}

/// The application a release's templates are filled for (issue 1246):
/// its name, the release, the commit the release's metadata records,
/// empty when it records none, and the deployment that owns it.
pub fn release_app(
    app: &str,
    id: &str,
    spec: &ReleaseSpec,
    deployment: &str,
) -> muru_config::templates::App {
    muru_config::templates::App {
        name: app.to_owned(),
        release: id.to_owned(),
        revision: spec.metadata.get("commit").cloned().unwrap_or_default(),
        deployment: deployment.to_owned(),
    }
}

/// [`release_places`] for an application's record as given: the one the
/// daemon has, or the one a deploy's file would leave (issue 1200).
#[allow(clippy::too_many_arguments)]
pub fn release_places_of(
    state: &Path,
    record: Option<crate::model::App>,
    deployment: &str,
    shared: &Shared,
    app: &str,
    id: &str,
    spec: &ReleaseSpec,
    owner: Option<u32>,
) -> Places {
    let places = Places {
        data: record.as_ref().map(|record| app_data(state, record)),
        static_dir: Some(static_dir(state, app, id)),
        owner,
        app: Some(release_app(app, id, spec, deployment)),
        ..Places::default()
    };

    // The application's own tables, over the machine-wide ones.

    let bound = record
        .as_ref()
        .map_or_else(|| Ok(Bindings::new()), app_bindings);
    let set = record
        .as_ref()
        .map_or_else(|| Ok(muru_config::vars::Settings::new()), app_vars);

    let (bound, set) = match (bound, set) {
        (Ok(bound), Ok(set)) => (bound, set),
        (Err(error), _) | (_, Err(error)) => return places.with_named(Err(error)),
    };

    with_names(
        places,
        &spec.source,
        &muru_config::places::Sources {
            declared: &spec.places,
            bound: &bound,
            shared: Some(&shared.places),
            used: &uses(spec),
            refuse_unused: false,
        },
        &muru_config::vars::Sources {
            declared: &spec.vars,
            bound: &set,
            shared: Some(&shared.vars),
            used: &var_uses(spec),
            refuse_unused: false,
        },
        How {
            place: &|name| how_to_bind(app, name),
            var: &|name| how_to_set(app, name),
        },
    )
}

/// The layer a listing gives Muru's own places, `data`, `media`,
/// `uploads` and `static` (issue 1054).
pub const MURU_LAYER: &str = "Muru";

/// The layer a listing gives a place or a var whose value is the one the
/// project declares.
pub const PROJECT_LAYER: &str = "the project";

/// The line beneath every listing of a release's places and vars.
pub const LISTING_NOTE: &str = "places and vars are what a start resolves now; a change reaches the processes started after it";

/// What a release's named places and vars were given from, beside what
/// they resolved to, for a listing (issue 1054): what the project
/// declares, what its way of running binds and sets (an application's
/// tables under the daemon, a run's layers without one) and, under a
/// daemon, its machine-wide tables.
pub struct Given<'a> {
    /// The places the project declares.
    pub declared_places: &'a BTreeMap<String, muru_config::places::Declaration>,
    /// The vars the project declares.
    pub declared_vars: &'a BTreeMap<String, muru_config::vars::Declaration>,
    /// What the way of running binds.
    pub bound: &'a Bindings,
    /// What the way of running sets.
    pub set: &'a muru_config::vars::Settings,
    /// The daemon's machine-wide places and vars, when there is a
    /// daemon.
    pub shared: Option<&'a Shared>,
}

/// A release's places and vars as the listings show them (issue 1054):
/// `release show`, a deploy's plan, `debug inspect` and the effective
/// state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    /// Muru's places, then the named ones.
    pub places: Vec<pb::NamedValue>,
    /// The vars.
    pub vars: Vec<pb::NamedValue>,
    /// Why the named places and vars cannot be resolved now, when they
    /// cannot; empty otherwise.
    pub error: String,
}

impl Places {
    /// The places and vars as a listing shows them, each with the layer
    /// that gave its value: the way of running's own, else the daemon's
    /// machine-wide one, else the project's declaration, as they are
    /// resolved (`named::resolve`).
    pub fn listing(&self, given: &Given<'_>) -> Listing {
        let muru = |name: &str, path: &Path| pb::NamedValue {
            name: name.to_owned(),
            value: path.display().to_string(),
            layer: MURU_LAYER.to_owned(),
            ..pb::NamedValue::default()
        };

        let mut places = Vec::new();

        if let Some(dirs) = &self.data {
            places.push(muru("data", &dirs.data));
            places.push(muru("media", &dirs.media));
            places.push(muru("uploads", &dirs.uploads));
        }

        if let Some(dir) = &self.static_dir {
            places.push(muru("static", dir));
        }

        let shared_places = given.shared.map(|shared| &shared.places);
        let shared_vars = given.shared.map(|shared| &shared.vars);

        for (name, place) in &self.named {
            let shared = shared_places.and_then(|shared| shared.get(name));

            let (layer, written) = match (given.bound.get(name), shared) {
                (Some(bound), _) => (bound.origin.clone(), Some(bound.value.as_str())),
                (None, Some(shared)) => (
                    format!("the daemon's {}", shared.origin),
                    Some(shared.value.as_str()),
                ),
                (None, None) => (
                    PROJECT_LAYER.to_owned(),
                    given
                        .declared_places
                        .get(name)
                        .and_then(muru_config::places::Declaration::default),
                ),
            };

            // A place given through another says which.

            places.push(pb::NamedValue {
                name: name.clone(),
                value: place.path.display().to_string(),
                layer,
                written: written
                    .filter(|text| muru_config::places::reference(text).is_some())
                    .unwrap_or_default()
                    .to_owned(),
                undeclared: !given.declared_places.contains_key(name),
            });
        }

        let vars = self
            .vars
            .iter()
            .map(|(name, value)| {
                let shared = shared_vars.and_then(|shared| shared.get(name));

                let (layer, written) = match (given.set.get(name), shared) {
                    (Some(set), _) => (set.origin.clone(), Some(set.value.as_str())),
                    (None, Some(shared)) => (
                        format!("the daemon's {}", shared.origin),
                        Some(shared.value.as_str()),
                    ),
                    (None, None) => (
                        PROJECT_LAYER.to_owned(),
                        given
                            .declared_vars
                            .get(name)
                            .and_then(muru_config::vars::Declaration::default),
                    ),
                };

                // A var built from a template shows the template.

                pb::NamedValue {
                    name: name.clone(),
                    value: self.var_shown(name, value),
                    layer,
                    written: written
                        .filter(|text| text.contains("${"))
                        .unwrap_or_default()
                        .to_owned(),
                    undeclared: !given.declared_vars.contains_key(name),
                }
            })
            .collect();

        Listing {
            places,
            vars,
            error: self.unresolved.clone().unwrap_or_default(),
        }
    }
}

/// What a listing says of where one place or var came from, after its
/// value: its layer, the place it was given through or the template it
/// was built from, and that the project does not declare it.
pub fn described(entry: &pb::NamedValue, place: bool) -> String {
    let mut parts = vec![entry.layer.clone()];

    if !entry.written.is_empty() {
        parts.push(match place {
            true => format!("as {}", entry.written),
            false => format!("the template {}", entry.written),
        });
    }

    if entry.undeclared {
        parts.push("not declared by the project".to_owned());
    }

    parts.join("; ")
}

/// A release's places and vars as a start under the daemon would resolve
/// them now (issue 1054): its application's tables as they are, over the
/// daemon's machine-wide ones, over what its source declares.
pub fn release_listing(
    state: &Path,
    store: &crate::store::Store,
    shared: &Shared,
    app: &str,
    id: &str,
    spec: &ReleaseSpec,
) -> Listing {
    release_listing_of(
        state,
        store.app(app).ok(),
        &crate::deployments::of_app(store, app),
        shared,
        app,
        id,
        spec,
    )
}

/// [`release_listing`] for an application's record as given.
pub fn release_listing_of(
    state: &Path,
    record: Option<crate::model::App>,
    deployment: &str,
    shared: &Shared,
    app: &str,
    id: &str,
    spec: &ReleaseSpec,
) -> Listing {
    let places = release_places_of(
        state,
        record.clone(),
        deployment,
        shared,
        app,
        id,
        spec,
        None,
    );
    let bound = record
        .as_ref()
        .and_then(|record| app_bindings(record).ok())
        .unwrap_or_default();
    let set = record
        .as_ref()
        .and_then(|record| app_vars(record).ok())
        .unwrap_or_default();

    places.listing(&Given {
        declared_places: &spec.places,
        declared_vars: &spec.vars,
        bound: &bound,
        set: &set,
        shared: Some(shared),
    })
}

/// What a release's creation does with its places under the daemon:
/// its named places are resolved, so one that is not bound or not
/// declared fails the deploy, what it serves is checked against its
/// application's data directory, as the application's table has it now,
/// and its static directory is made empty, since a release of the same
/// name may have left files.
pub fn prepare_release(
    state: &Path,
    store: &crate::store::Store,
    shared: &Shared,
    app: &str,
    id: &str,
    spec: &ReleaseSpec,
) -> Result<(), String> {
    let places = release_places(state, store, shared, app, id, spec, None);

    check_release(spec, &places)?;
    empty_static(&static_dir(state, app, id))
}

/// Where a part that is itself a symbolic link leads, resolved; none for
/// a part that is not a link, whatever the directories above it are.
pub fn link_target(path: &Path) -> Option<PathBuf> {
    path.symlink_metadata()
        .ok()
        .filter(std::fs::Metadata::is_symlink)
        .map(|_| muru_config::places::resolve(path))
}

/// The file system types on which SQLite's locks and its WAL index do
/// not hold, by mountinfo's name (with a FUSE file system's subtype).
const NETWORK_FILESYSTEMS: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "9p",
    "ceph",
    "glusterfs",
    "lustre",
    "gpfs",
    "afs",
    "beegfs",
    "fuse.sshfs",
    "fuse.glusterfs",
    "fuse.s3fs",
    "fuse.rclone",
    "fuse.juicefs",
    "fuse.gcsfuse",
    "fuse.mountpoint-s3",
    "fuse.cephfs",
    "fuse.grpcfuse",
];

/// Whether a file system type, as mountinfo names it, is one shared over
/// a network.
pub fn is_network(kind: &str) -> bool {
    NETWORK_FILESYSTEMS.contains(&kind)
}

/// What `muructl data show` and `muructl data check` say of an
/// application's data directory: each part where it is and leads, its
/// owner, mode and file system, whether it is a file hint root, what it
/// holds when `sizes` asks, whether the uploads part shares the upload
/// spool's file system, and the warnings. `none` says why there is no
/// data directory, when `dirs` is none.
pub fn describe(
    app: &str,
    dirs: Option<&DataDirs>,
    none: &str,
    expected_uid: u32,
    spool: Option<&Path>,
    sizes: bool,
) -> pb::AppData {
    let mut answer = pb::AppData {
        app: app.to_owned(),
        expected_uid,
        expected_owner: crate::processes::user_name(expected_uid),
        spool: spool
            .map(|spool| spool.display().to_string())
            .unwrap_or_default(),
        ..Default::default()
    };

    let Some(dirs) = dirs else {
        none.clone_into(&mut answer.none);
        return answer;
    };

    for (name, path) in dirs.parts() {
        let metadata = std::fs::metadata(path).ok();
        let kind = muru_common::mounts::mount_of(path)
            .map(|mount| mount.kind)
            .unwrap_or_default();

        answer.parts.push(pb::DataPart {
            name: name.to_owned(),
            path: path.display().to_string(),
            resolved: link_target(path)
                .map(|resolved| resolved.display().to_string())
                .unwrap_or_default(),
            exists: metadata.as_ref().is_some_and(std::fs::Metadata::is_dir),
            owner_uid: metadata.as_ref().map_or(0, |metadata| metadata.uid()),
            owner: metadata
                .as_ref()
                .map(|metadata| crate::processes::user_name(metadata.uid()))
                .unwrap_or_default(),
            mode: metadata
                .as_ref()
                .map_or(0, |metadata| metadata.mode() & 0o7777),
            network: is_network(&kind),
            filesystem: kind,
            root: name == "media",
            bytes: sizes.then(|| {
                let mut measure = crate::disk::Measure::default();
                measure.add(path);
                measure.total().used
            }),
        });
    }

    // The uploads part shares the spool's file system when the two are
    // on one device, and upload.save() then links rather than copies.

    let device = |path: &Path| std::fs::metadata(path).ok().map(|metadata| metadata.dev());
    answer.spool_shared = match (spool.and_then(device), device(&dirs.uploads)) {
        (Some(spool), Some(uploads)) => spool == uploads,
        _ => false,
    };

    answer.warnings = warnings(dirs, &answer);
    answer
}

/// What `muructl data check` reports, from a description: a database
/// file in media, where a file hint could send it, a part on a network
/// file system, and a part that is not the application's user's.
fn warnings(dirs: &DataDirs, described: &pb::AppData) -> Vec<String> {
    let mut warnings = Vec::new();

    for part in &described.parts {
        if !part.exists {
            continue;
        }

        if part.network {
            warnings.push(format!(
                "the {} directory {} is on {}, a network file system, where SQLite's locks and \
                 its WAL index do not hold; keep a database on a local file system",
                part.name, part.path, part.filesystem
            ));
        }

        if part.owner_uid != described.expected_uid {
            let owner = if part.owner.is_empty() {
                format!("uid {}", part.owner_uid)
            } else {
                part.owner.clone()
            };

            let expected = if described.expected_owner.is_empty() {
                format!("uid {}", described.expected_uid)
            } else {
                described.expected_owner.clone()
            };

            warnings.push(format!(
                "the {} directory {} belongs to {owner}, and the application runs as {expected}",
                part.name, part.path
            ));
        }
    }

    for database in databases(&dirs.media) {
        warnings.push(format!(
            "{} is a database file in the media part, which file hints and static entries \
             serve; keep it in the data directory",
            database.display()
        ));
    }

    warnings
}

/// The database files beneath `dir`, without following symbolic links:
/// `*.db`, `*.sqlite`, `*.sqlite3`, and a `-wal` file.
fn databases(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];

    // The part itself may be a link, which is followed; what is beneath
    // it is not.

    let mut first = true;

    while let Some(directory) = pending.pop() {
        let entries = if first {
            first = false;
            std::fs::read_dir(&directory)
        } else {
            match directory.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() => std::fs::read_dir(&directory),
                _ => continue,
            }
        };

        let Ok(entries) = entries else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };

            if kind.is_dir() {
                pending.push(path);
                continue;
            }

            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let database = [".db", ".sqlite", ".sqlite3", "-wal"]
                .iter()
                .any(|suffix| name.ends_with(suffix));

            if kind.is_file() && database {
                found.push(path);
            }
        }
    }

    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("muru-places-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_data_directory_is_made_with_its_parts_and_what_is_there_is_left() {
        let base = scratch("make");
        let dirs = DataDirs::new(base.join("data/shop"), None, None);
        make_data(&dirs, None, DATA_MODE).unwrap();

        for (_, path) in dirs.parts() {
            let metadata = std::fs::metadata(path).unwrap();
            assert!(metadata.is_dir());
            assert_eq!(metadata.mode() & 0o777, 0o700, "{}", path.display());
        }

        // A part already there, a link to another disk among them, is
        // left as it is.

        std::fs::remove_dir(&dirs.media).unwrap();
        std::fs::create_dir(base.join("disk")).unwrap();
        std::fs::set_permissions(base.join("disk"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink(base.join("disk"), &dirs.media).unwrap();
        make_data(&dirs, None, DATA_MODE).unwrap();
        assert!(dirs.media.symlink_metadata().unwrap().is_symlink());
        assert_eq!(
            std::fs::metadata(base.join("disk")).unwrap().mode() & 0o777,
            0o755
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_releases_static_directory_is_made_empty() {
        let base = scratch("static");
        let dir = static_dir(&base, "shop", "r1");
        assert_eq!(dir, base.join("static/shop/r1"));
        std::fs::create_dir_all(dir.join("old")).unwrap();
        std::fs::write(dir.join("old/site.css"), "x").unwrap();

        empty_static(&dir).unwrap();
        assert!(dir.is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_named_places_directory_is_made_only_when_it_asks_and_with_its_mode() {
        // Issue 1030.

        let base = std::env::temp_dir().join(format!("muru-named-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let place = |path: &str, create: Create, mode: Option<u32>| Named {
            path: base.join(path),
            create,
            mode,
            base: muru_config::places::Base::Path,
        };

        // A place inside another is made after it, whatever their names,
        // and each directory made has the mode, whatever the umask.

        let named = BTreeMap::from([
            (
                "archive".to_owned(),
                place("reports/archive", Create::Dir, None),
            ),
            (
                "reports".to_owned(),
                place("reports", Create::Dir, Some(0o750)),
            ),
            (
                "deep".to_owned(),
                place("a/b/c", Create::Parents, Some(0o711)),
            ),
        ]);
        make_named(&named, None).unwrap();
        let mode = |path: &str| base.join(path).metadata().unwrap().mode() & 0o7777;
        assert_eq!(mode("reports"), 0o750);
        assert!(base.join("reports/archive").is_dir());
        assert_eq!(
            (mode("a"), mode("a/b"), mode("a/b/c")),
            (0o711, 0o711, 0o711)
        );

        // What is there is left as it is, and made again is no error.

        std::fs::set_permissions(base.join("reports"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        make_named(&named, None).unwrap();
        assert_eq!(mode("reports"), 0o700);

        // A missing directory nothing asked for is refused, and so is
        // one whose parent is missing when the directory alone is asked.

        let missing = BTreeMap::from([("gone".to_owned(), place("gone", Create::No, None))]);
        let refused = make_named(&missing, None).unwrap_err();
        assert!(
            refused.starts_with("place gone: the directory ")
                && refused.ends_with("does not exist; make it, or set create on the place"),
            "{refused}"
        );
        let orphan = BTreeMap::from([("x".to_owned(), place("no/x", Create::Dir, None))]);
        assert!(
            make_named(&orphan, None)
                .unwrap_err()
                .starts_with("place x: making the directory ")
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_variables_name_each_place_the_release_has() {
        let places = Places {
            data: Some(DataDirs::new(PathBuf::from("/srv/data/shop"), None, None)),
            static_dir: Some(PathBuf::from("/srv/static/shop/r1")),
            named: BTreeMap::from([(
                "data_sets".to_owned(),
                Named {
                    path: PathBuf::from("/srv/research"),
                    create: Create::No,
                    mode: None,
                    base: muru_config::places::Base::Path,
                },
            )]),
            ..Places::default()
        };
        assert_eq!(
            places.variables().last().unwrap(),
            &(
                "MURU_PLACE_DATA_SETS".to_owned(),
                "/srv/research".to_owned()
            )
        );
        assert_eq!(
            places.env_value(Path::new("/src"), "HF_HOME", "data_sets:hf"),
            Ok("/srv/research/hf".to_owned())
        );
        assert_eq!(
            places.env_value(Path::new("/src"), "DB", "data:"),
            Ok("/srv/data/shop".to_owned())
        );
        let names: Vec<String> = places
            .variables()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(
            names,
            [
                "MURU_DATA_DIR",
                "MURU_MEDIA_DIR",
                "MURU_UPLOADS_DIR",
                "MURU_STATIC_DIR",
                "MURU_PLACE_DATA_SETS"
            ]
        );
        assert!(Places::default().variables().is_empty());
    }

    #[test]
    fn a_releases_templates_name_its_application_and_say_when_no_commit_is_known() {
        use muru_config::templates::Names as _;

        // The application is the release's: its name, its id, the
        // commit its metadata records and the deployment that owns it.

        let mut spec = crate::store::tests::spec();
        spec.metadata
            .insert("commit".to_owned(), "4f2a9c1".to_owned());
        let app = release_app("shop", "r3", &spec, "store");

        let places = Places {
            vars: BTreeMap::from([(
                "prefix".to_owned(),
                "${app:name}:${app:release}:$$".to_owned(),
            )]),
            ..Places::default()
        };
        let source = Path::new("/src");

        // With no application known, a reference and a var that names
        // one have no value; a listing shows the var as it is kept.

        let unknown = places.of(source);
        assert!(
            unknown
                .app("X", "name")
                .unwrap_err()
                .contains("no application is known")
        );
        assert_eq!(
            unknown.var("X", "prefix").unwrap_err(),
            "env X: var prefix names its application, and no application is known here"
        );
        assert_eq!(
            places.var_shown("prefix", &places.vars["prefix"]),
            "${app:name}:${app:release}:$$"
        );

        let places = places.for_app(app);
        let known = places.of(source);
        assert_eq!(known.app("X", "revision").unwrap(), "4f2a9c1");
        assert_eq!(known.app("X", "deployment").unwrap(), "store");
        assert_eq!(known.var("X", "prefix").unwrap(), "shop:r3:$");

        // A run names each release a reload starts.

        let next = places.clone().for_release("r4");
        assert_eq!(next.of(source).var("X", "prefix").unwrap(), "shop:r4:$");

        // A revision that a template names and no commit gives is said;
        // one that nothing names, or that a commit gives, is not.

        assert_eq!(revision_note(&spec), None);
        spec.metadata.clear();
        assert_eq!(revision_note(&spec), None);
        spec.env.push(crate::model::EnvSpec {
            value: None,
            template: Some("${app:name}@${app:revision}".to_owned()),
            ..crate::model::EnvSpec::plain("SENTRY_RELEASE", "")
        });
        assert!(
            revision_note(&spec)
                .unwrap()
                .starts_with("the revision is unknown, so ${app:revision} is empty")
        );
        spec.metadata
            .insert("commit".to_owned(), "4f2a9c1".to_owned());
        assert_eq!(revision_note(&spec), None);
    }

    #[test]
    fn a_releases_vars_are_resolved_with_its_places_and_its_templates_take_both() {
        use muru_config::templates::Names as _;

        let places = || Places {
            data: Some(DataDirs::new(PathBuf::from("/srv/data/shop"), None, None)),
            ..Places::default()
        };
        let how = How {
            place: &|name| format!("--place {name}=DIR"),
            var: &|name| format!("--var {name}=VALUE"),
        };

        let declared: BTreeMap<String, muru_config::vars::Declaration> = toml::from_str(
            "queue = 'shop'\nwork_dir = '${place:data}/work/${var:queue}'\n\
             cache = '${place:scratch}/cache'\nbroker = {}\n",
        )
        .unwrap();
        let mut set = muru_config::vars::Settings::new();
        let table = BTreeMap::from([("broker".to_owned(), "redis://b".to_owned())]);
        muru_config::vars::set(&mut set, &table, "--var").unwrap();

        // A place only a var's value names is the release's, as one a
        // setting names is, and is not a binding nothing uses.

        let mut bound = Bindings::new();
        muru_config::places::bind(
            &mut bound,
            &BTreeMap::from([(
                "scratch".to_owned(),
                muru_config::places::Binding::Path("/mnt/scratch".to_owned()),
            )]),
            Path::new("/"),
            "--place",
            muru_config::places::Paths::Any,
        )
        .unwrap();

        let resolve = |set: &muru_config::vars::Settings, used: &[(String, String)]| {
            with_names(
                places(),
                Path::new("/src"),
                &muru_config::places::Sources {
                    declared: &BTreeMap::new(),
                    bound: &bound,
                    shared: None,
                    used: &[],
                    refuse_unused: true,
                },
                &muru_config::vars::Sources {
                    declared: &declared,
                    bound: set,
                    shared: None,
                    used,
                    refuse_unused: true,
                },
                how,
            )
        };

        let resolved = resolve(&set, &[]);
        assert_eq!(resolved.unresolved, None);
        assert_eq!(resolved.vars["work_dir"], "/srv/data/shop/work/shop");
        assert_eq!(resolved.vars["cache"], "/mnt/scratch/cache");
        assert_eq!(resolved.named["scratch"].path, Path::new("/mnt/scratch"));

        // A template takes a var as it takes a place, and no variable
        // names one.

        let names = resolved.of(Path::new("/src"));
        assert_eq!(names.var("QUEUE", "queue"), Ok("shop".to_owned()));
        assert_eq!(
            names.var("QUEUE", "nope"),
            Err("env QUEUE: var \"nope\" is not declared".to_owned())
        );
        assert!(
            resolved
                .variables()
                .iter()
                .all(|(_, value)| value != "shop")
        );

        // What cannot be resolved is why the release has none of either.

        let unset = resolve(&muru_config::vars::Settings::new(), &[]);
        assert_eq!(
            unset.unresolved.as_deref(),
            Some("var broker has no value: set it with --var broker=VALUE")
        );
        assert_eq!(
            unset.of(Path::new("/src")).var("QUEUE", "queue"),
            Err("var broker has no value: set it with --var broker=VALUE".to_owned())
        );

        let used = [("env QUEUE".to_owned(), "queu".to_owned())];
        assert_eq!(
            resolve(&set, &used).unresolved.as_deref(),
            Some("env QUEUE: var \"queu\" is not declared; did you mean \"queue\"?")
        );
    }

    #[test]
    fn a_listing_says_where_each_place_and_var_came_from() {
        // Issue 1054: Muru's places, then the named ones, and the vars,
        // each with the layer that gave its value: the way of running's
        // own over the daemon's machine-wide one over the project's.

        let declared_places: BTreeMap<String, muru_config::places::Declaration> =
            toml::from_str("reports = 'media:reports'\n").unwrap();
        let declared_vars: BTreeMap<String, muru_config::vars::Declaration> =
            toml::from_str("queue = 'shop'\nerrors = '${var:queue}-errors'\nbroker = {}\n")
                .unwrap();

        let mut bound = Bindings::new();
        muru_config::places::bind(
            &mut bound,
            &BTreeMap::from([(
                "scratch".to_owned(),
                muru_config::places::Binding::Path("/mnt/scratch".to_owned()),
            )]),
            Path::new("/"),
            "[app.shop.places]",
            muru_config::places::Paths::Any,
        )
        .unwrap();

        let mut set = muru_config::vars::Settings::new();
        let table = BTreeMap::from([("broker".to_owned(), "redis://app".to_owned())]);
        muru_config::vars::set(&mut set, &table, "[app.shop.vars]").unwrap();

        let mut shared = Shared::default();
        let table = BTreeMap::from([("queue".to_owned(), "node-queue".to_owned())]);
        muru_config::vars::set(&mut shared.vars, &table, "[vars]").unwrap();

        let places = with_names(
            Places {
                data: Some(DataDirs::new(PathBuf::from("/srv/data/shop"), None, None)),
                static_dir: Some(PathBuf::from("/srv/static/shop/r1")),
                ..Places::default()
            },
            Path::new("/src"),
            &muru_config::places::Sources {
                declared: &declared_places,
                bound: &bound,
                shared: Some(&shared.places),
                used: &[],
                refuse_unused: false,
            },
            &muru_config::vars::Sources {
                declared: &declared_vars,
                bound: &set,
                shared: Some(&shared.vars),
                used: &[],
                refuse_unused: false,
            },
            How {
                place: &|name| format!("--place {name}=DIR"),
                var: &|name| format!("--var {name}=VALUE"),
            },
        );

        let listing = places.listing(&Given {
            declared_places: &declared_places,
            declared_vars: &declared_vars,
            bound: &bound,
            set: &set,
            shared: Some(&shared),
        });
        let lines = |entries: &[pb::NamedValue], place: bool| {
            entries
                .iter()
                .map(|entry| {
                    format!(
                        "{} {} ({})",
                        entry.name,
                        entry.value,
                        described(entry, place)
                    )
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(listing.error, "");
        assert_eq!(
            lines(&listing.places, true),
            [
                "data /srv/data/shop (Muru)",
                "media /srv/data/shop/media (Muru)",
                "uploads /srv/data/shop/uploads (Muru)",
                "static /srv/static/shop/r1 (Muru)",
                "reports /srv/data/shop/media/reports (the project; as media:reports)",
                "scratch /mnt/scratch ([app.shop.places]; not declared by the project)",
            ]
        );
        assert_eq!(
            lines(&listing.vars, false),
            [
                "broker redis://app ([app.shop.vars])",
                "errors node-queue-errors (the project; the template ${var:queue}-errors)",
                "queue node-queue (the daemon's [vars])",
            ]
        );
    }

    #[test]
    fn a_machine_wide_var_is_built_from_machine_wide_vars_and_places_alone() {
        let mut shared = Shared::default();
        muru_config::places::bind(
            &mut shared.places,
            &BTreeMap::from([(
                "research".to_owned(),
                muru_config::places::Binding::Path("/srv/research".to_owned()),
            )]),
            Path::new("/"),
            "[places]",
            muru_config::places::Paths::Any,
        )
        .unwrap();

        let vars = |entries: &[(&str, &str)]| {
            let table = entries
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            let mut set = muru_config::vars::Settings::new();
            muru_config::vars::set(&mut set, &table, "[vars]").unwrap();
            set
        };

        shared.vars = vars(&[
            ("broker", "redis://node"),
            ("index", "${place:research}/index/${var:broker}"),
        ]);

        // A node's own service takes them, with no release.

        let resolved = shared.resolved();
        assert_eq!(resolved.unresolved, None);
        assert_eq!(resolved.vars["index"], "/srv/research/index/redis://node");

        // A place an application alone has, and a var that is not the
        // table's, give a machine-wide var no value.

        let named = shared_named(&shared.places);

        let error = shared_vars(&vars(&[("work", "${place:data}/work")]), &named).unwrap_err();
        assert_eq!(
            error,
            "[vars] var work: ${place:data} names no place of the daemon's [places] table; a \
             machine-wide var cannot refer to a place an application alone has"
        );

        let error = shared_vars(&vars(&[("a", "${var:b}"), ("b", "${var:a}")]), &named);
        assert_eq!(
            error.unwrap_err(),
            "[vars] var a refers to itself: a -> b -> a"
        );
        assert_eq!(
            shared_vars(&vars(&[("a", "${var:queue}")]), &named).unwrap_err(),
            "[vars] var a: ${var:queue} names no var of this table; a machine-wide var refers \
             to other machine-wide vars and to the daemon's [places] alone"
        );
    }

    #[test]
    fn a_description_warns_of_a_database_in_media_and_a_part_of_another_user() {
        let base = scratch("describe");
        let dirs = DataDirs::new(base.join("data"), None, None);
        make_data(&dirs, None, DATA_MODE).unwrap();
        std::fs::create_dir_all(dirs.media.join("exports")).unwrap();
        std::fs::write(dirs.media.join("exports/copy.sqlite3"), "x").unwrap();
        std::fs::write(dirs.media.join("report.pdf"), "x").unwrap();
        std::fs::write(dirs.data.join("app.db"), "x").unwrap();
        let owner = std::fs::metadata(&base).unwrap().uid();

        let described = describe("shop", Some(&dirs), "", owner, Some(&dirs.data), true);
        let names: Vec<&str> = described
            .parts
            .iter()
            .map(|part| part.name.as_str())
            .collect();
        assert_eq!(names, ["data", "media", "uploads"]);
        assert!(
            described
                .parts
                .iter()
                .all(|part| part.exists && part.mode == 0o700)
        );
        assert!(described.parts[1].root && !described.parts[0].root);
        assert!(described.parts[0].bytes.is_some());
        assert!(described.spool_shared);
        assert_eq!(described.warnings.len(), 1, "{:?}", described.warnings);
        assert!(described.warnings[0].contains("exports/copy.sqlite3"));

        let other = describe("shop", Some(&dirs), "", owner + 1, None, false);
        assert!(other.parts[0].bytes.is_none());
        assert_eq!(
            other
                .warnings
                .iter()
                .filter(|warning| warning.contains("and the application runs as"))
                .count(),
            3
        );

        let none = describe(
            "shop",
            None,
            "no data directory was named",
            owner,
            None,
            false,
        );
        assert!(none.parts.is_empty());
        assert_eq!(none.none, "no data directory was named");

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn network_file_systems_are_known_by_name() {
        assert!(is_network("nfs4"));
        assert!(is_network("fuse.sshfs"));
        assert!(!is_network("ext4"));
        assert!(!is_network("tmpfs"));
    }
}
