//! Where `muructl run`, `muructl serve` and a project's own commands put
//! an application's places (design specification section 13.8, issues
//! 849 and 850): its data directory, with the media and uploads parts,
//! and its directory of built static files.
//!
//! A development run keeps both in the user state location, under
//! `runs/NAME-HASH`, never in the project, which is usually a git
//! checkout. `muructl serve` has a data directory only when one is named,
//! normally a mounted volume, and its static directory is `staticfiles`
//! in the project, filled when the image is built. A command run on its
//! own takes one of the two ways (issue 1105): the run's, so a migration
//! run beside `muructl run` migrates the database it serves, or serve's
//! in an environment a deployment build made, so a migration Job writes
//! where the serving containers read.
//!
//! The project's named places (issue 1030) are bound here for each way:
//! a run by its project's run table, `muru.local.toml` and `--place`,
//! and serve by its table, `MURU_SERVE_PLACE_NAME` and `--place`. Its
//! named values (issue 1042) are set by the same layers, in the same
//! order, from the tables beside those (`run_layers` and `serve_layers`
//! say the order once for both), and the two are resolved together by
//! the code the daemon uses (`with_named`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muru_config::places::{Binding, Bindings, Committed, DataDirs, Paths, Place};
use muru_controller::model::Within;
use muru_controller::places::Places;

/// The hex SHA-256 of a project's resolved path, which keeps two checkouts
/// of one project apart.
pub fn project_hash(project: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;

    let resolved = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());

    ring::digest::digest(&ring::digest::SHA256, resolved.as_os_str().as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The directory a development run keeps a project's places in.
pub fn run_location(project: &Path, name: &str) -> PathBuf {
    muru_config::places::run_places(
        &muru_controller::locations::user_state(),
        name,
        &project_hash(project),
    )
}

/// A development run's places: the data directory `data_dir` names, a
/// relative one taken from the project, else `data` in the run's
/// location, and `static` there.
pub fn for_run(project: &Path, name: &str, data_dir: Option<&Path>) -> Places {
    let location = run_location(project, name);

    let data = match data_dir {
        Some(dir) if dir.is_absolute() => dir.to_path_buf(),
        Some(dir) => project.join(dir),
        None => location.join("data"),
    };

    Places {
        data: Some(DataDirs::new(data, None, None)),
        static_dir: Some(location.join("static")),
        ..Places::default()
    }
}

/// `--place NAME=DIR` as a table of bindings.
fn flag_bindings(flags: &[(String, String)]) -> BTreeMap<String, Binding> {
    flags
        .iter()
        .map(|(name, dir)| (name.clone(), Binding::Path(dir.clone())))
        .collect()
}

/// Which of the two kinds of name a project declares a table is of: the
/// tables, the option and the variable of each are named alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Noun {
    /// Named places: `[places]`, `--place`, `MURU_SERVE_PLACE_NAME`.
    Places,
    /// Named values: `[vars]`, `--var`, `MURU_SERVE_VAR_NAME`.
    Vars,
}

impl Noun {
    /// The key of its tables.
    fn table(self) -> &'static str {
        match self {
            Noun::Places => "places",
            Noun::Vars => "vars",
        }
    }

    /// Its option.
    fn flag(self) -> &'static str {
        match self {
            Noun::Places => "--place",
            Noun::Vars => "--var",
        }
    }

    /// What its variables for `muructl serve` start with.
    fn serve_prefix(self) -> &'static str {
        match self {
            Noun::Places => muru_config::places::SERVE_PLACE_VARIABLE_PREFIX,
            Noun::Vars => muru_config::vars::SERVE_VAR_VARIABLE_PREFIX,
        }
    }

    /// Its variables for `muructl serve`, as a message names them.
    fn serve_variable(self) -> String {
        format!("{}NAME", self.serve_prefix())
    }
}

/// One table of what a way of running gives a project's names, with
/// where it was written, and for a place where a relative path is taken
/// from and what paths it may hold.
pub struct Layer<T> {
    table: T,
    base: PathBuf,
    origin: String,
    paths: Paths,
}

/// The tables a development run lays over a project's declarations
/// (issues 1030 and 1042), each over the one before, the same for its
/// places and its vars: the project's run table, the table of the
/// project's muru.local.toml, when it has one, and the option. A
/// relative path is the project's in all three, with no `..` (issue
/// 1159): the run table is committed and so names directories in the
/// project alone, while muru.local.toml and the option are one machine's
/// and may name an absolute path as well.
pub fn run_layers<T>(
    noun: Noun,
    project: &Path,
    table: T,
    local: Option<T>,
    flags: T,
) -> Vec<Layer<T>> {
    let project = std::path::absolute(project).unwrap_or_else(|_| project.to_path_buf());

    let mut layers = vec![Layer {
        table,
        base: project.clone(),
        origin: format!("[tool.muru.run.{}]", noun.table()),
        paths: Paths::InProject(Committed::Run),
    }];

    if let Some(table) = local {
        layers.push(Layer {
            table,
            base: project.clone(),
            origin: format!("[{}] in {}", noun.table(), muru_config::LOCAL_FILE),
            paths: Paths::InProjectOrAbsolute,
        });
    }

    layers.push(Layer {
        table: flags,
        base: project,
        origin: noun.flag().to_owned(),
        paths: Paths::InProjectOrAbsolute,
    });

    layers
}

/// The tables `muructl serve` lays over a project's declarations, each
/// over the one before, the same for its places and its vars: the serve
/// table's, the serve file's when one is named (issue 1158), the
/// `MURU_SERVE_PLACE_NAME` or `MURU_SERVE_VAR_NAME` variables and the
/// option. A relative path is the project's in all four, with no `..`
/// (issue 1159). The serve table is committed with the project and so
/// names directories in it alone; the serve file, the variables and the
/// option are set where the image's layout is written and may name an
/// absolute path.
pub fn serve_layers<T>(
    noun: Noun,
    project: &Path,
    table: T,
    files: Vec<(&Path, T)>,
    variables: T,
    flags: T,
) -> Vec<Layer<T>> {
    let project = std::path::absolute(project).unwrap_or_else(|_| project.to_path_buf());

    let files = files.into_iter().map(|(path, table)| {
        (
            table,
            format!("[{}] in {}", noun.table(), path.display()),
            Paths::InProjectOrAbsolute,
        )
    });

    [(
        table,
        format!("[tool.muru.serve.{}]", noun.table()),
        Paths::InProject(Committed::Serve),
    )]
    .into_iter()
    .chain(files)
    .chain([
        (variables, noun.serve_variable(), Paths::InProjectOrAbsolute),
        (flags, noun.flag().to_owned(), Paths::InProjectOrAbsolute),
    ])
    .map(|(table, origin, paths)| Layer {
        table,
        base: project.clone(),
        origin,
        paths,
    })
    .collect()
}

/// What one way of running gives a project's names: where it binds the
/// named places and what it sets the vars to, each with where it was
/// written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Given {
    /// The bindings of the named places.
    pub places: Bindings,
    /// The values of the vars.
    pub vars: muru_config::vars::Settings,
}

impl Given {
    /// Lay the layers of places and of vars over what is given.
    fn lay(
        &mut self,
        places: Vec<Layer<&BTreeMap<String, Binding>>>,
        vars: Vec<Layer<&BTreeMap<String, String>>>,
    ) -> anyhow::Result<()> {
        for layer in places {
            muru_config::places::bind(
                &mut self.places,
                layer.table,
                &layer.base,
                &layer.origin,
                layer.paths,
            )
            .map_err(anyhow::Error::msg)?;
        }

        for layer in vars {
            muru_config::vars::set(&mut self.vars, layer.table, &layer.origin)
                .map_err(anyhow::Error::msg)?;
        }

        Ok(())
    }
}

/// The tables of one file, or the options of one command line, for a
/// project's names: its places' and its vars'.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tables {
    /// The bindings of places.
    pub places: BTreeMap<String, Binding>,
    /// The values of vars.
    pub vars: BTreeMap<String, String>,
}

impl Tables {
    /// The tables of `--place NAME=DIR` and `--var NAME=VALUE`.
    pub fn of_flags(places: &[(String, String)], vars: &[(String, String)]) -> Self {
        Self {
            places: flag_bindings(places),
            vars: vars.iter().cloned().collect(),
        }
    }

    /// The tables the `MURU_SERVE_PLACE_NAME` and `MURU_SERVE_VAR_NAME`
    /// variables of an environment make, each by the name in lower case.
    pub fn of_serve_variables(variables: impl Iterator<Item = (String, String)>) -> Self {
        let variables: Vec<(String, String)> = variables.collect();

        let named = |noun: Noun| {
            variables
                .iter()
                .filter_map(move |(name, value)| {
                    let name = name.strip_prefix(noun.serve_prefix())?;
                    Some((name.to_ascii_lowercase(), value.clone()))
                })
                .filter(|(name, _)| !name.is_empty())
        };

        Self {
            places: named(Noun::Places)
                .map(|(name, value)| (name, Binding::Path(value)))
                .collect(),
            vars: named(Noun::Vars).collect(),
        }
    }
}

/// What a development run gives the project's names (issues 1030 and
/// 1042): `table` is the project's run table's, `local` the
/// muru.local.toml's with the file's path, and `flags` the command
/// line's, laid as `run_layers` orders them, a relative path taken from
/// `project` in each.
pub fn run_given(
    project: &Path,
    table: &Tables,
    local: Option<(&Path, &Tables)>,
    flags: &Tables,
) -> anyhow::Result<Given> {
    let mut given = Given::default();

    given.lay(
        run_layers(
            Noun::Places,
            project,
            &table.places,
            local.map(|(_, tables)| &tables.places),
            &flags.places,
        ),
        run_layers(
            Noun::Vars,
            project,
            &table.vars,
            local.map(|(_, tables)| &tables.vars),
            &flags.vars,
        ),
    )?;

    Ok(given)
}

/// What `muructl serve` gives the project's names: `table` is the serve
/// table's, `file` the serve file's with its path, `variables` the
/// environment's and `flags` the command line's, laid as `serve_layers`
/// orders them.
pub fn serve_given(
    project: &Path,
    table: &Tables,
    files: &[(PathBuf, Tables)],
    variables: &Tables,
    flags: &Tables,
) -> anyhow::Result<Given> {
    let mut given = Given::default();

    given.lay(
        serve_layers(
            Noun::Places,
            project,
            &table.places,
            files
                .iter()
                .map(|(path, tables)| (path.as_path(), &tables.places))
                .collect(),
            &variables.places,
            &flags.places,
        ),
        serve_layers(
            Noun::Vars,
            project,
            &table.vars,
            files
                .iter()
                .map(|(path, tables)| (path.as_path(), &tables.vars))
                .collect(),
            &variables.vars,
            &flags.vars,
        ),
    )?;

    Ok(given)
}

/// A way of running a project: where its places come from, how a place
/// with no directory is said to be bound, and what its clean
/// environment settings are. A command run on its own takes one or the
/// other (issue 1105).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Way {
    /// `muructl run`'s.
    Run,
    /// `muructl serve`'s.
    Serve,
}

impl Way {
    /// The way a value of `MURU_COMMAND_AS` names, `run` or `serve`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "run" => Some(Self::Run),
            "serve" => Some(Self::Serve),
            _ => None,
        }
    }

    /// Its name, as `--as` and `MURU_COMMAND_AS` take it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Serve => "serve",
        }
    }
}

/// The places a project's settings refer to by name (issue 1030), each
/// with the setting that does: its file hint roots and its mounts', the
/// static entries in force, and the `env` values and the command lines
/// of the project, its services and its commands.
pub fn uses(
    table: &muru_config::ToolMuru,
    static_dirs: &[muru_config::StaticDir],
    env: &BTreeMap<String, muru_config::EnvValue>,
) -> Vec<(String, String)> {
    use muru_config::places::used_name;

    let mut uses = Vec::new();
    let mut add = |setting: String, name: Option<&str>| {
        if let Some(name) = name {
            uses.push((setting, name.to_owned()));
        }
    };

    for root in &table.sendfile_roots {
        add("[tool.muru] sendfile_roots".to_owned(), used_name(root));
    }

    for (mount, settings) in &table.mounts {
        for root in settings.sendfile_roots.iter().flatten() {
            add(
                format!("[tool.muru] mount {mount}: sendfile_roots"),
                used_name(root),
            );
        }
    }

    for entry in static_dirs {
        add(format!("static {}", entry.path), used_name(&entry.dir));
    }

    // Issues 1031 and 1039: a place a template or an argument of a
    // command line names is used as a place value's is.

    uses.extend(
        in_templates(table, env, &|value| value.places(), &|text| {
            muru_config::templates::places_in(text)
        })
        .into_iter()
        .filter_map(|(setting, place)| {
            let name = muru_config::places::env_place_name(&place)?.to_owned();
            Some((setting, name))
        }),
    );

    uses
}

/// The vars a project's templates refer to (issue 1042), each with the
/// setting that does: the `env` templates and the command lines of the
/// project, its services and its commands.
pub fn var_uses(
    table: &muru_config::ToolMuru,
    env: &BTreeMap<String, muru_config::EnvValue>,
) -> Vec<(String, String)> {
    in_templates(table, env, &|value| value.vars(), &|text| {
        muru_config::templates::vars_in(text)
    })
}

/// What a project's templates name of the application they are filled
/// for (issue 1246), each one of `templates::App::NAMES`: in its `env`
/// templates and command lines, those of its services and commands, and
/// the values of its vars, declared and given.
pub fn app_uses(
    table: &muru_config::ToolMuru,
    env: &BTreeMap<String, muru_config::EnvValue>,
    given: &Given,
) -> Vec<String> {
    use muru_config::templates::app_in;

    let of_value = |value: &muru_config::EnvValue| match value {
        muru_config::EnvValue::Template(value) => app_in(&value.template),
        _ => Vec::new(),
    };

    let declared = table.vars.values().filter_map(|var| var.default());
    let set = given.vars.values().map(|var| var.value.as_str());

    in_templates(table, env, &of_value, &|text| app_in(text))
        .into_iter()
        .map(|(_, name)| name)
        .chain(declared.chain(set).flat_map(app_in))
        .collect()
}

/// The application a run's or a container's templates are filled for
/// (issue 1246): there are no deployments, so the deployment is the
/// application's own name, the one a daemon gives an application that
/// nothing else places.
pub fn app(name: &str, release: &str, revision: Option<String>) -> muru_config::templates::App {
    muru_config::templates::App {
        name: name.to_owned(),
        release: release.to_owned(),
        revision: revision.unwrap_or_default(),
        deployment: name.to_owned(),
    }
}

/// What says that `${app:revision}` is empty, where a project's
/// templates name it and no commit is known: `how` says what gives one.
pub fn revision_unknown(how: &str) -> String {
    format!("the revision is unknown, so ${{app:revision}} is empty: {how}")
}

/// What gives a development run its revision.
pub const RUN_REVISION: &str = "the project is in no git checkout with a commit";

/// What gives a container its revision.
pub const SERVE_REVISION: &str =
    "give the commit with --metadata commit=COMMIT or MURU_SERVE_METADATA_COMMIT";

/// The one walk of a project's `env` tables and command lines for the
/// names they refer to, places or vars: `of_value` gives those of an
/// `env` value and `in_text` those of a text read as a template.
fn in_templates(
    table: &muru_config::ToolMuru,
    env: &BTreeMap<String, muru_config::EnvValue>,
    of_value: &dyn Fn(&muru_config::EnvValue) -> Vec<String>,
    in_text: &dyn Fn(&str) -> Vec<String>,
) -> Vec<(String, String)> {
    let mut uses = Vec::new();
    let mut add = |setting: String, names: Vec<String>| {
        uses.extend(names.into_iter().map(|name| (setting.clone(), name)));
    };

    for (variable, value) in env {
        add(format!("[tool.muru.env] {variable}"), of_value(value));
    }

    for (service, settings) in &table.services {
        for (variable, value) in &settings.env {
            add(
                format!("[tool.muru.services.{service}.env] {variable}"),
                of_value(value),
            );
        }

        for (key, _, text) in settings.texts() {
            add(
                format!("[tool.muru.services.{service}] {key}"),
                in_text(text),
            );
        }
    }

    for (command, settings) in &table.commands {
        for (variable, value) in &settings.env {
            add(
                format!("[tool.muru.commands.{command}.env] {variable}"),
                of_value(value),
            );
        }

        for argument in &settings.run {
            add(
                format!("[tool.muru.commands.{command}] run"),
                in_text(argument),
            );
        }
    }

    uses
}

/// The places with the project's named places and its vars resolved
/// against them (issues 1030 and 1042): what the project declares, with
/// what this way of running gives. Refused, saying which name and why:
/// one with neither a default nor anything given, one that is not
/// declared, a cycle, and one that is given and that nothing declares or
/// uses. The resolution is the daemon's (`with_names`).
pub fn with_named(
    places: Places,
    table: &muru_config::ToolMuru,
    given: &Given,
    uses: &[(String, String)],
    var_uses: &[(String, String)],
    project: &Path,
    way: Way,
) -> anyhow::Result<Places> {
    let how_place = |name: &str| match way {
        Way::Run => format!("[places] in muru.local.toml or --place {name}=DIR"),
        Way::Serve => format!(
            "--place {name}=DIR, {} or [tool.muru.serve.places]",
            muru_config::places::place_variable(name).replace(
                muru_config::places::PLACE_VARIABLE_PREFIX,
                muru_config::places::SERVE_PLACE_VARIABLE_PREFIX
            )
        ),
    };

    let how_var = |name: &str| match way {
        Way::Run => format!("[vars] in muru.local.toml or --var {name}=VALUE"),
        Way::Serve => format!(
            "--var {name}=VALUE, {} or [tool.muru.serve.vars]",
            muru_config::vars::serve_variable(name)
        ),
    };

    let places = muru_controller::places::with_names(
        places,
        project,
        &muru_config::places::Sources {
            declared: &table.places,
            bound: &given.places,
            shared: None,
            used: uses,
            refuse_unused: true,
        },
        &muru_config::vars::Sources {
            declared: &table.vars,
            bound: &given.vars,
            shared: None,
            used: var_uses,
            refuse_unused: true,
        },
        muru_controller::places::How {
            place: &how_place,
            var: &how_var,
        },
    );

    match &places.unresolved {
        Some(error) => Err(anyhow::Error::msg(error.clone())),
        None => Ok(places),
    }
}

/// The value of each `env` entry of a project as a process is given it:
/// text as written, a place's absolute path (issue 1030) and a
/// template's value (issue 1031), resolved against what the process
/// starts from, less the place variables its processes do not inherit,
/// with the project's own place variables and what Muru sets, `set`, over
/// it, as a daemon resolves a release's (issue 1055). What it starts
/// from is `start`, the clean environment's base (issue 1052), or with
/// none the environment muructl has. A secret is what `secrets` binds
/// its name to.
pub fn env_values(
    env: &BTreeMap<String, muru_config::EnvValue>,
    project: &Path,
    places: &Places,
    start: Option<&[(String, String)]>,
    set: &[(String, String)],
    secrets: &crate::secret_bindings::Bindings,
) -> Result<Vec<(String, String)>, String> {
    // The environment is copied only for a template to refer to.

    let templated = env
        .values()
        .any(|value| matches!(value, muru_config::EnvValue::Template(_)));

    let base = if templated {
        let (own, unset) = variables(places);

        let started: Vec<(String, String)> = match start {
            Some(start) => start.to_vec(),
            None => std::env::vars().collect(),
        };

        let mut base: Vec<(String, String)> = started
            .into_iter()
            .filter(|(name, _)| !unset.contains(name))
            .collect();
        base.extend(own);
        base.retain(|(name, _)| !set.iter().any(|(key, _)| key == name));
        base.extend(set.iter().cloned());
        base
    } else {
        Vec::new()
    };

    // The project's own table over what muructl has: its templates are
    // resolved by the code the daemon uses (issue 1034).

    let (specs, values) = env_read(
        muru_config::templates::Scope::ENV,
        env,
        project,
        places,
        secrets,
    )?;

    muru_config::templates::resolve_over(
        values,
        &muru_controller::model::EnvSpec::declared_env(&specs),
        &base,
        muru_config::templates::References {
            scope: muru_config::templates::Scope::ENV,
            names: &places.of(project),
            own: &muru_config::templates::no_own,
            secret: &muru_config::templates::no_secret,
        },
    )
}

/// An `env` table as `env_read` gives it: each variable as recorded, and
/// the value of each that is text or a place.
pub type EnvRead = (Vec<muru_controller::model::EnvSpec>, Vec<(String, String)>);

/// One `env` table read where there is no daemon, by the code the daemon
/// uses (issue 1034): each variable as recorded, for the table's
/// templates to be resolved from, and the value of each that is text or
/// a place (`commands::values_without_stores`). `scope` says whose table
/// it is, the project's own or a service's. A secret is what `secrets`
/// binds its name to.
pub fn env_read(
    scope: muru_config::templates::Scope,
    env: &BTreeMap<String, muru_config::EnvValue>,
    project: &Path,
    places: &Places,
    secrets: &crate::secret_bindings::Bindings,
) -> Result<EnvRead, String> {
    let specs = env
        .iter()
        .map(|(name, value)| muru_controller::config::env_spec_from_table(scope, name, value))
        .collect::<Result<Vec<_>, _>>()?;

    let values =
        muru_controller::commands::values_without_stores(&specs, project, places, &|entry| {
            secrets.deliver(entry)
        })?;

    Ok((specs, values))
}

/// What `muructl serve` was told of the places: each setting as given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeDirs {
    /// `--data-dir`, `MURU_SERVE_DATA_DIR` or `data_dir`.
    pub data: Option<String>,
    /// `--media-dir`, a relative one taken from the data directory.
    pub media: Option<String>,
    /// `--uploads-dir`, a relative one taken from the data directory.
    pub uploads: Option<String>,
    /// `--static-dir`, a relative one taken from the project.
    pub static_dir: Option<String>,
}

/// `muructl serve`'s places: a data directory only when one is named,
/// its parts within it unless named, and the static directory named or
/// `staticfiles` in the project.
pub fn for_serve(project: &Path, dirs: &ServeDirs) -> anyhow::Result<Places> {
    let data = match &dirs.data {
        Some(data) => {
            let data = Path::new(data);

            let data = if data.is_absolute() {
                data.to_path_buf()
            } else {
                project.join(data)
            };

            Some(DataDirs::new(
                data,
                dirs.media.as_deref(),
                dirs.uploads.as_deref(),
            ))
        }
        None => {
            for (flag, given) in [
                ("--media-dir", &dirs.media),
                ("--uploads-dir", &dirs.uploads),
            ] {
                anyhow::ensure!(
                    given.is_none(),
                    "{flag} names a part of the data directory, and there is none; name it with \
                     --data-dir"
                );
            }

            None
        }
    };

    let static_dir = Path::new(
        dirs.static_dir
            .as_deref()
            .unwrap_or(muru_config::places::SERVE_STATIC_DIR),
    );

    Ok(Places {
        data,
        static_dir: Some(if static_dir.is_absolute() {
            static_dir.to_path_buf()
        } else {
            project.join(static_dir)
        }),
        ..Places::default()
    })
}

/// `muructl serve`'s data directory must be there and writable, since it
/// is a volume the container is given: Muru makes the parts in it, not
/// the directory itself.
pub fn check_volume(places: &Places) -> anyhow::Result<()> {
    let Some(dirs) = &places.data else {
        return Ok(());
    };

    let data = &dirs.data;
    anyhow::ensure!(
        data.is_dir(),
        "the data directory {} does not exist; mount a volume there (a Docker volume, or a \
         Kubernetes PersistentVolumeClaim), or leave --data-dir out",
        data.display()
    );

    let probe = data.join(format!(".muru-write-check-{}", std::process::id()));

    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(error) => anyhow::bail!(
            "the data directory {} cannot be written ({error}); mount a volume there that the \
             container's user can write, or leave --data-dir out",
            data.display()
        ),
    }
}

/// Make what is missing of the places: the data directory and its parts
/// with `mode`, the static directory when `make_static`, and the
/// directory of each named place that asks for it, a missing one that
/// does not being refused.
///
/// Issue 1102: `muructl serve`'s static directory is the image's, filled
/// when it is built, so it is not made: an image that runs as a user who
/// cannot write the project, or on a read-only root filesystem, starts
/// without one, and its `static:` entries fall through to the
/// application.
pub fn make(places: &Places, mode: u32, make_static: bool) -> anyhow::Result<()> {
    if let Some(dirs) = &places.data {
        muru_controller::places::make_data(dirs, None, mode).map_err(anyhow::Error::msg)?;
    }

    if let Some(dir) = places.static_dir.as_ref().filter(|_| make_static) {
        std::fs::create_dir_all(dir).map_err(|error| {
            anyhow::anyhow!(
                "making the static directory {} failed: {error}",
                dir.display()
            )
        })?;
    }

    muru_controller::places::make_named(&places.named, None).map_err(anyhow::Error::msg)
}

/// The places' lines at start-up: each part, where a link leads, and
/// which is a file hint root.
pub fn lines(places: &Places) -> Vec<String> {
    let mut lines = Vec::new();
    let shown = |path: &Path| match muru_controller::places::link_target(path) {
        Some(resolved) => format!("{} -> {}", path.display(), resolved.display()),
        None => path.display().to_string(),
    };

    match &places.data {
        Some(dirs) => {
            lines.push(format!("data     {}", shown(&dirs.data)));
            lines.push(format!("media    {}, a file hint root", shown(&dirs.media)));
            lines.push(format!("uploads  {}", shown(&dirs.uploads)));
        }
        None => lines.push(
            "data     none; --data-dir or MURU_SERVE_DATA_DIR names one, normally a volume"
                .to_owned(),
        ),
    }

    // Issue 1102: serve's static directory, which it does not make, may
    // not be there.

    if let Some(dir) = &places.static_dir {
        let missing = if dir.exists() { "" } else { " (not there)" };
        lines.push(format!("static   {}{missing}", shown(dir)));
    }

    // Issue 1030: each named place, lined up by the longest name.

    let width = places.named.keys().map(String::len).max().unwrap_or(0);

    for (name, place) in &places.named {
        lines.push(format!("place {name:width$}  {}", shown(&place.path)));
    }

    // Issue 1042: each var, likewise.

    let width = places.vars.keys().map(String::len).max().unwrap_or(0);

    for (name, value) in &places.vars {
        lines.push(format!("var {name:width$}  {value}"));
    }

    lines
}

/// A static entry's directory, resolved against the places: a relative
/// path from the project, `media:` and `static:` from what they name,
/// with which of the two it was. An entry that is one machine's own
/// (issue 1158) may name an absolute path.
pub fn static_directory(
    dir: &str,
    machine: bool,
    project: &Path,
    places: &Places,
) -> anyhow::Result<(PathBuf, Option<Within>)> {
    let place = if machine {
        Place::parse_machine(dir)
    } else {
        Place::parse_in(dir, Some(project))
    }
    .map_err(anyhow::Error::msg)?;
    let resolved = place
        .resolve(project, &places.provided())
        .map_err(anyhow::Error::msg)?;

    let within = match place {
        Place::Media(_) => Some(Within::Media),
        Place::Static(_) => Some(Within::Static),
        Place::Named(name, _) => Some(Within::Place(name.to_owned())),
        Place::Path(_) | Place::Source(_) | Place::Data(_) | Place::Uploads(_) => None,
    };

    Ok((resolved, within))
}

/// Whether a directory has nothing in it, or is not there.
pub fn is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |mut entries| entries.next().is_none())
}

/// Make what is missing of the run's places for a command run on its own
/// (issue 1105), as `make` does. When the data directory or the static
/// directory cannot be made, as under a home a container's user cannot
/// write, the command gets neither, and what could not be made is given
/// back for the line that says so, rather than the command failing
/// before it starts. A named place that cannot be made is an error, as
/// under `muructl run`.
pub fn make_for_command(places: &mut Places) -> anyhow::Result<Option<String>> {
    let mut failed = Vec::new();

    if let Some(dirs) = &places.data
        && let Err(error) =
            muru_controller::places::make_data(dirs, None, muru_controller::places::DATA_MODE)
    {
        failed.push(error);
    }

    if let Some(dir) = &places.static_dir
        && let Err(error) = std::fs::create_dir_all(dir)
    {
        failed.push(format!(
            "making the static directory {} failed: {error}",
            dir.display()
        ));
    }

    muru_controller::places::make_named(&places.named, None).map_err(anyhow::Error::msg)?;

    if failed.is_empty() {
        return Ok(None);
    }

    places.data = None;
    places.static_dir = None;

    Ok(Some(format!(
        "{}, so the command runs without the run's data and static directories, MURU_DATA_DIR, \
         MURU_MEDIA_DIR, MURU_UPLOADS_DIR and MURU_STATIC_DIR unset; MURU_COMMAND_AS=serve, or \
         --as serve, gives it muructl serve's places",
        failed.join("; ")
    )))
}

/// The variables a process of the project is given for its places, and
/// those it must not inherit because it has no such place.
pub fn variables(places: &Places) -> (Vec<(String, String)>, Vec<String>) {
    let set = places.variables();
    let inherited: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| name.starts_with(muru_config::places::PLACE_VARIABLE_PREFIX))
        .collect();

    let unset = muru_config::places::VARIABLES
        .iter()
        .map(|name| (*name).to_owned())
        .chain(inherited)
        .filter(|name| !set.iter().any(|(key, _)| key == name))
        .collect();

    (set, unset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_keeps_its_places_by_the_projects_name_and_path() {
        let project = tempfile::tempdir().unwrap();
        let places = for_run(project.path(), "shop", None);
        let dirs = places.data.as_ref().unwrap();
        let location = run_location(project.path(), "shop");

        assert_eq!(dirs.data, location.join("data"));
        assert_eq!(dirs.media, location.join("data/media"));
        assert_eq!(
            places.static_dir.as_deref(),
            Some(&*location.join("static"))
        );
        assert!(
            !dirs.data.starts_with(project.path()),
            "never inside the project"
        );

        let name = location.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("shop-") && name.len() == "shop-".len() + 12,
            "{name}"
        );

        // Another checkout of the same project is kept apart.

        let other = tempfile::tempdir().unwrap();
        assert_ne!(run_location(other.path(), "shop"), location);

        // A data directory named is used, a relative one in the project.

        let moved = for_run(project.path(), "shop", Some(Path::new("var")));
        assert_eq!(moved.data.unwrap().data, project.path().join("var"),);
    }

    #[test]
    fn a_place_a_command_line_names_is_used() {
        let table: muru_config::ToolMuru = toml::from_str(
            "entrypoint = 'shop:app'\n\
             [services.thumbs]\ncommand = ['thumbs', '--cache', '${place:cache}/thumbs']\n\
             readiness = { unix = '${place:sockets}/thumbs.sock' }\n\
             liveness = { command = ['probe', '${place:probes}'] }\n\
             [commands.export]\nrun = ['export', '${place:exports}/${input:day}', '{models}']\n\
             inputs.day = {}\n",
        )
        .unwrap();

        assert_eq!(
            uses(&table, &[], &BTreeMap::new()),
            [
                ("[tool.muru.services.thumbs] command", "cache"),
                ("[tool.muru.services.thumbs] readiness.unix", "sockets"),
                ("[tool.muru.services.thumbs] liveness.command", "probes"),
                ("[tool.muru.commands.export] run", "exports"),
            ]
            .map(|(setting, place)| (setting.to_owned(), place.to_owned()))
        );
    }

    #[test]
    fn each_way_of_running_lays_its_places_and_its_vars_in_one_order() {
        let tables = |place: &str, var: &str| Tables {
            places: BTreeMap::from([("datasets".to_owned(), Binding::Path(place.to_owned()))]),
            vars: BTreeMap::from([("queue".to_owned(), var.to_owned())]),
        };
        let origins = |given: &Given| {
            (
                given.places["datasets"].origin.clone(),
                given.vars["queue"].origin.clone(),
            )
        };
        let project = Path::new("/app");
        let local = tables("/mnt/local", "local");
        let none = Tables::default();

        // A run: its table, muru.local.toml, the options.

        let run = |local: Option<&Tables>, flags: &Tables| {
            let local = local.map(|tables| (Path::new("/app/muru.local.toml"), tables));
            run_given(project, &tables("sample", "run"), local, flags).unwrap()
        };

        let given = run(None, &none);
        assert_eq!(given.places["datasets"].value, "/app/sample");
        assert_eq!(given.vars["queue"].value, "run");
        assert_eq!(
            origins(&given),
            (
                "[tool.muru.run.places]".to_owned(),
                "[tool.muru.run.vars]".to_owned()
            )
        );
        assert_eq!(
            origins(&run(Some(&local), &none)),
            (
                "[places] in muru.local.toml".to_owned(),
                "[vars] in muru.local.toml".to_owned()
            )
        );

        let flags = Tables::of_flags(
            &[("datasets".to_owned(), "/mnt/flag".to_owned())],
            &[("queue".to_owned(), "flag".to_owned())],
        );
        let given = run(Some(&local), &flags);
        assert_eq!(given.vars["queue"].value, "flag");
        assert_eq!(origins(&given), ("--place".to_owned(), "--var".to_owned()));

        // Serve: its table, its variables, the options.

        let variables = Tables::of_serve_variables(
            [
                ("MURU_SERVE_PLACE_DATASETS", "/datasets"),
                ("MURU_SERVE_VAR_QUEUE", "variable"),
                ("MURU_SERVE_VAR_", "nothing"),
                ("MURU_SERVE_LISTEN", "0.0.0.0:8000"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into_iter(),
        );
        assert_eq!(variables, tables("/datasets", "variable"));

        let serve = |variables: &Tables, flags: &Tables| {
            serve_given(project, &tables("table", "table"), &[], variables, flags).unwrap()
        };
        assert_eq!(serve(&none, &none).vars["queue"].value, "table");
        assert_eq!(serve(&none, &none).places["datasets"].value, "/app/table");

        let given = serve(&variables, &none);
        assert_eq!(given.places["datasets"].value, "/datasets");
        assert_eq!(
            origins(&given),
            (
                "MURU_SERVE_PLACE_NAME".to_owned(),
                "MURU_SERVE_VAR_NAME".to_owned()
            )
        );
        assert_eq!(serve(&variables, &flags).vars["queue"].value, "flag");

        // What a table sets is checked with where it was written.

        let bad = Tables::of_flags(&[], &[("queue".to_owned(), "$x".to_owned())]);
        let error = run_given(project, &none, None, &bad).unwrap_err();
        assert!(
            error.to_string().starts_with("--var: var queue: the value"),
            "{error}"
        );
    }

    #[test]
    fn a_binding_is_checked_by_where_it_is_written() {
        // Issue 1159: each source of a project's bindings, with what it
        // makes of a directory in the project, one that leaves it, an
        // absolute path, a place reference and a name with a colon in
        // it. A relative path is the project's in every one.

        let project = Path::new("/home/me/proj");
        let none = Tables::default();
        let of = |path: &str| Tables {
            places: BTreeMap::from([("reports".to_owned(), Binding::Path(path.to_owned()))]),
            vars: BTreeMap::new(),
        };

        type Source<'a> = (
            &'a str,
            Box<dyn Fn(&str) -> anyhow::Result<Given> + 'a>,
            bool,
        );

        let sources: Vec<Source<'_>> = vec![
            (
                "[tool.muru.run.places]",
                Box::new(|path| run_given(project, &of(path), None, &none)),
                false,
            ),
            (
                "[places] in muru.local.toml",
                Box::new(|path| {
                    let local = of(path);
                    let file = Path::new("/home/me/proj/muru.local.toml");
                    run_given(project, &none, Some((file, &local)), &none)
                }),
                true,
            ),
            (
                "--place",
                Box::new(|path| run_given(project, &none, None, &of(path))),
                true,
            ),
            (
                "[tool.muru.serve.places]",
                Box::new(|path| serve_given(project, &of(path), &[], &none, &none)),
                false,
            ),
            (
                "MURU_SERVE_PLACE_NAME",
                Box::new(|path| serve_given(project, &none, &[], &of(path), &none)),
                true,
            ),
            (
                "--place",
                Box::new(|path| serve_given(project, &none, &[], &none, &of(path))),
                true,
            ),
        ];

        for (origin, given, absolute) in &sources {
            let bound = |path: &str| {
                given(path).map(|given| {
                    assert_eq!(given.places["reports"].origin, *origin);
                    given.places["reports"].value.clone()
                })
            };

            assert_eq!(bound("out").unwrap(), "/home/me/proj/out", "{origin}");
            assert_eq!(bound("other:sub").unwrap(), "other:sub", "{origin}");
            assert_eq!(bound("./x:y").unwrap(), "/home/me/proj/x:y", "{origin}");

            for leaves in ["../out", "sub/../out"] {
                let refused = bound(leaves).unwrap_err().to_string();
                assert!(refused.contains("has a .. in it"), "{origin}: {refused}");
                assert!(refused.starts_with(origin), "{origin}: {refused}");
            }

            match (bound("/srv/out"), absolute) {
                (Ok(path), true) => assert_eq!(path, "/srv/out", "{origin}"),
                (Err(error), false) => {
                    assert!(error.to_string().contains("is an absolute path"), "{error}")
                }
                (other, _) => panic!("{origin}: {other:?}"),
            }
        }

        // A refusal says what to write instead.

        let refused = |given: anyhow::Result<Given>| given.unwrap_err().to_string();
        assert!(
            refused(run_given(project, &of("/srv/out"), None, &none)).ends_with(
                "bind a directory elsewhere in muru.local.toml or with --place reports=DIR"
            )
        );
        assert!(
            refused(serve_given(project, &of("/srv/out"), &[], &none, &none)).ends_with(
                "bind a directory elsewhere with MURU_SERVE_PLACE_REPORTS=DIR or --place \
                 reports=DIR"
            )
        );
        assert!(
            refused(run_given(project, &none, None, &of("../out")))
                .ends_with("give an absolute path for a directory elsewhere")
        );
    }

    #[test]
    fn a_var_a_template_or_a_command_line_names_is_used() {
        let table: muru_config::ToolMuru = toml::from_str(
            "entrypoint = 'shop:app'\n\
             [env]\nQUEUE = { template = '${var:queue}' }\nPLAIN = '${var:plain}'\n\
             [services.worker]\ncommand = ['worker', '-Q', '${var:queue}']\n\
             env.LEVEL = { template = '${var:level}' }\n\
             [commands.purge]\nrun = ['purge', '${var:queue}/${place:data}']\n",
        )
        .unwrap();

        assert_eq!(
            var_uses(&table, &table.env),
            [
                ("[tool.muru.env] QUEUE", "queue"),
                ("[tool.muru.services.worker.env] LEVEL", "level"),
                ("[tool.muru.services.worker] command", "queue"),
                ("[tool.muru.commands.purge] run", "queue"),
            ]
            .map(|(setting, var)| (setting.to_owned(), var.to_owned()))
        );
        assert!(uses(&table, &[], &table.env).is_empty());
    }

    #[test]
    fn serve_has_a_data_directory_only_when_one_is_named() {
        let project = Path::new("/app");
        let none = for_serve(project, &ServeDirs::default()).unwrap();
        assert!(none.data.is_none());
        assert_eq!(
            none.static_dir.as_deref(),
            Some(Path::new("/app/staticfiles"))
        );
        assert_eq!(
            variables(&none).1,
            ["MURU_DATA_DIR", "MURU_MEDIA_DIR", "MURU_UPLOADS_DIR"]
        );

        let named = for_serve(
            project,
            &ServeDirs {
                data: Some("/data".to_owned()),
                media: Some("/shared/media".to_owned()),
                uploads: None,
                static_dir: Some("collected".to_owned()),
            },
        )
        .unwrap();
        let dirs = named.data.unwrap();
        assert_eq!(dirs.media, Path::new("/shared/media"));
        assert_eq!(dirs.uploads, Path::new("/data/uploads"));
        assert_eq!(
            named.static_dir.as_deref(),
            Some(Path::new("/app/collected"))
        );

        let refused = for_serve(
            project,
            &ServeDirs {
                media: Some("/shared/media".to_owned()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(refused.to_string().contains("--data-dir"), "{refused}");
    }

    #[test]
    fn a_volume_that_is_not_there_is_refused_naming_the_mount() {
        let missing = for_serve(
            Path::new("/app"),
            &ServeDirs {
                data: Some("/nowhere/muru-data".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
        let refused = check_volume(&missing).unwrap_err().to_string();
        assert!(refused.contains("mount a volume there"), "{refused}");

        let there = tempfile::tempdir().unwrap();
        let places = for_serve(
            Path::new("/app"),
            &ServeDirs {
                data: Some(there.path().display().to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(check_volume(&places).is_ok());
    }

    #[test]
    fn serves_static_directory_is_not_made_and_is_said_when_it_is_not_there() {
        // Issue 1102: a static directory that cannot be made, here one
        // under a file, as under a project the image's user cannot write.

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("app"), b"").unwrap();

        let places = for_serve(&root.path().join("app"), &ServeDirs::default()).unwrap();
        make(&places, 0o770, false).unwrap();
        assert!(make(&places, 0o770, true).is_err());

        let static_dir = places.static_dir.as_deref().unwrap();
        assert!(!static_dir.exists());
        assert!(
            lines(&places).contains(&format!("static   {} (not there)", static_dir.display())),
            "{:?}",
            lines(&places)
        );

        // One that is there is shown as it is, and a run's is made.

        let made = root.path().join("static");
        let run = Places {
            static_dir: Some(made.clone()),
            ..for_run(root.path(), "shop", Some(&root.path().join("data")))
        };
        make(&run, muru_controller::places::DATA_MODE, true).unwrap();
        assert!(made.is_dir());
        assert!(
            lines(&run).contains(&format!("static   {}", made.display())),
            "{:?}",
            lines(&run)
        );
    }

    #[test]
    fn a_command_gets_none_of_the_runs_places_when_they_cannot_be_made() {
        // Issue 1105: places under a file, as under a home the user
        // cannot write, are left out with a line naming what could not be
        // made and the way that has none to make.

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("home"), b"").unwrap();

        let mut places = Places {
            static_dir: Some(root.path().join("home/static")),
            ..for_run(root.path(), "shop", Some(&root.path().join("home/data")))
        };
        let line = make_for_command(&mut places).unwrap().unwrap();

        assert_eq!(places.data, None);
        assert_eq!(places.static_dir, None);
        assert!(line.contains("making the data directory"), "{line}");
        assert!(line.contains("making the static directory"), "{line}");
        assert!(line.contains("MURU_COMMAND_AS=serve"), "{line}");
        assert_eq!(
            variables(&places).1[..4],
            [
                "MURU_DATA_DIR",
                "MURU_MEDIA_DIR",
                "MURU_UPLOADS_DIR",
                "MURU_STATIC_DIR"
            ]
        );

        // One that cannot be made takes the other with it.

        let mut places = Places {
            static_dir: Some(root.path().join("home/static")),
            ..for_run(root.path(), "shop", Some(&root.path().join("data")))
        };
        let line = make_for_command(&mut places).unwrap().unwrap();
        assert!(!line.contains("making the data directory"), "{line}");
        assert_eq!(places.data, None);

        // Places that can be made are made and kept, with nothing said.

        let made = Places {
            static_dir: Some(root.path().join("static")),
            ..for_run(root.path(), "shop", Some(&root.path().join("data")))
        };
        let mut kept = made.clone();
        assert_eq!(make_for_command(&mut kept).unwrap(), None);
        assert_eq!(kept, made);
        assert!(root.path().join("data/uploads").is_dir());
        assert!(root.path().join("static").is_dir());
    }

    #[test]
    fn a_way_is_named_run_or_serve() {
        assert_eq!(Way::parse("serve"), Some(Way::Serve));
        assert_eq!(Way::parse(" Run "), Some(Way::Run));
        assert_eq!(Way::parse("daemon"), None);
        assert_eq!(Way::Serve.name(), "serve");
    }
}
