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
//! own uses the run's, unless serve's variables name others, so a
//! migration run beside `muructl run` migrates the database it serves.
//!
//! The project's named places (issue 1030) are bound here for each of
//! the three: a run by its project's run table, `muru.local.toml` and
//! `--place`, serve by its table, `MURU_SERVE_PLACE_NAME` and `--place`,
//! and a command on its own by the run's with serve's variables over
//! them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muru_config::places::{Binding, Bindings, DataDirs, Declaration, Paths, Place};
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

/// A development run's bindings of the project's named places (issue
/// 1030), each over the one before: the project's run table, which
/// names directories in the project alone; `[places]` of the
/// muru.local.toml at `local`, a relative path taken from that file's
/// directory; and `--place`, a relative path taken from where the
/// command runs.
pub fn run_bindings(
    project: &Path,
    table: &BTreeMap<String, Binding>,
    local: Option<(&Path, &BTreeMap<String, Binding>)>,
    flags: &[(String, String)],
) -> anyhow::Result<Bindings> {
    let mut bound = Bindings::new();
    muru_config::places::bind(
        &mut bound,
        table,
        project,
        "[tool.muru.run.places]",
        Paths::InProject,
    )
    .map_err(anyhow::Error::msg)?;

    if let Some((file, places)) = local {
        let directory = file.parent().unwrap_or(project);
        let directory = std::path::absolute(directory).unwrap_or(directory.to_path_buf());

        muru_config::places::bind(
            &mut bound,
            places,
            &directory,
            &format!("[places] in {}", muru_config::LOCAL_FILE),
            Paths::Any,
        )
        .map_err(anyhow::Error::msg)?;
    }

    let here = std::env::current_dir().unwrap_or_else(|_| project.to_path_buf());
    muru_config::places::bind(
        &mut bound,
        &flag_bindings(flags),
        &here,
        "--place",
        Paths::Any,
    )
    .map_err(anyhow::Error::msg)?;

    Ok(bound)
}

/// The places `MURU_SERVE_PLACE_NAME` variables bind, by the place's
/// name in lower case, from an environment.
pub fn serve_variables(
    variables: impl Iterator<Item = (String, String)>,
) -> BTreeMap<String, Binding> {
    variables
        .filter_map(|(name, value)| {
            let place = name.strip_prefix(muru_config::places::SERVE_PLACE_VARIABLE_PREFIX)?;
            Some((place.to_ascii_lowercase(), Binding::Path(value)))
        })
        .filter(|(place, _)| !place.is_empty())
        .collect()
}

/// `muructl serve`'s bindings of the project's named places (issue
/// 1030), each over the one before: the serve table's, the
/// `MURU_SERVE_PLACE_NAME` variables and `--place`. A relative path is
/// taken from the project in all three, and an absolute one is allowed,
/// since a container's layout is its image's.
pub fn serve_bindings(
    project: &Path,
    table: &BTreeMap<String, Binding>,
    variables: &BTreeMap<String, Binding>,
    flags: &[(String, String)],
) -> anyhow::Result<Bindings> {
    let project = std::path::absolute(project).unwrap_or_else(|_| project.to_path_buf());
    let mut bound = Bindings::new();

    for (table, origin) in [
        (table, "[tool.muru.serve.places]"),
        (variables, "MURU_SERVE_PLACE_NAME"),
        (&flag_bindings(flags), "--place"),
    ] {
        muru_config::places::bind(&mut bound, table, &project, origin, Paths::Any)
            .map_err(anyhow::Error::msg)?;
    }

    Ok(bound)
}

/// How each way of running says a place with no directory is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// `muructl run`, and a command run on its own.
    Run,
    /// `muructl serve`.
    Serve,
}

/// The places a project's settings refer to by name (issue 1030), each
/// with the setting that does: its file hint roots and its mounts', the
/// static entries in force, and the `env` values of the project, its
/// services and its commands.
pub fn uses(
    table: &muru_config::ToolMuru,
    static_dirs: &[muru_config::StaticDir],
    env: &BTreeMap<String, muru_config::EnvValue>,
) -> Vec<(String, String)> {
    use muru_config::places::{env_place_name, used_name};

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

    // Issue 1031: a template's places are used as a place value's is.

    let places = |env: &BTreeMap<String, muru_config::EnvValue>| {
        env.iter()
            .flat_map(|(variable, value)| {
                value
                    .places()
                    .into_iter()
                    .map(|place| (variable.clone(), place))
            })
            .collect::<Vec<_>>()
    };

    for (variable, place) in places(env) {
        add(
            format!("[tool.muru.env] {variable}"),
            env_place_name(&place),
        );
    }

    // Issue 1039: a place an argument of a command line names is used
    // as one a variable names is.

    let places_in = muru_config::templates::places_in;

    for (service, settings) in &table.services {
        for (variable, place) in places(&settings.env) {
            add(
                format!("[tool.muru.services.{service}.env] {variable}"),
                env_place_name(&place),
            );
        }

        for (key, _, text) in settings.texts() {
            for place in places_in(text) {
                add(
                    format!("[tool.muru.services.{service}] {key}"),
                    env_place_name(&place),
                );
            }
        }
    }

    for (command, settings) in &table.commands {
        for (variable, place) in places(&settings.env) {
            add(
                format!("[tool.muru.commands.{command}.env] {variable}"),
                env_place_name(&place),
            );
        }

        for place in settings.run.iter().flat_map(|argument| places_in(argument)) {
            add(
                format!("[tool.muru.commands.{command}] run"),
                env_place_name(&place),
            );
        }
    }

    uses
}

/// The places with the project's named places resolved against them
/// (issue 1030): what the project declares, bound as this way of
/// running binds them. Refused, saying which place and why: one with
/// neither default nor binding, one that is not declared, a cycle, and
/// a bound place that nothing declares or uses.
pub fn with_named(
    places: Places,
    declared: &BTreeMap<String, Declaration>,
    bound: &Bindings,
    uses: &[(String, String)],
    project: &Path,
    way: Way,
) -> anyhow::Result<Places> {
    let how = |name: &str| match way {
        Way::Run => format!("[places] in muru.local.toml or --place {name}=DIR"),
        Way::Serve => format!(
            "--place {name}=DIR, {} or [tool.muru.serve.places]",
            muru_config::places::place_variable(name).replace(
                muru_config::places::PLACE_VARIABLE_PREFIX,
                muru_config::places::SERVE_PLACE_VARIABLE_PREFIX
            )
        ),
    };

    let named = muru_config::places::resolve_named(
        &muru_config::places::Sources {
            declared,
            bound,
            shared: None,
            used: uses,
            refuse_unused: true,
        },
        project,
        &places.provided(),
        &how,
    )
    .map_err(anyhow::Error::msg)?;

    Ok(places.with_named(Ok(named)))
}

/// The value of each `env` entry of a project as a process is given it:
/// text as written, a place's absolute path (issue 1030) and a
/// template's value (issue 1031), resolved against the environment
/// muructl has, less the place variables its processes do not inherit,
/// with the project's own place variables. A secret is refused with
/// `secret`, given the variable, since only a daemon resolves one.
pub fn env_values(
    env: &BTreeMap<String, muru_config::EnvValue>,
    project: &Path,
    places: &Places,
    secret: impl Fn(&str) -> String,
) -> Result<Vec<(String, String)>, String> {
    // The environment is copied only for a template to refer to.

    let templated = env
        .values()
        .any(|value| matches!(value, muru_config::EnvValue::Template(_)));

    let base = if templated {
        let (set, unset) = variables(places);
        let mut base: Vec<(String, String)> = std::env::vars()
            .filter(|(name, _)| !unset.contains(name))
            .collect();
        base.extend(set);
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
        &secret,
    )?;

    muru_config::templates::resolve_over(
        values,
        &muru_controller::model::EnvSpec::declared_env(&specs),
        &base,
        muru_config::templates::References {
            scope: muru_config::templates::Scope::ENV,
            place: &|variable, place| places.env_value(project, variable, place),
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
/// it is, the project's own or a service's. A secret is refused with
/// `secret`, given the variable.
pub fn env_read(
    scope: muru_config::templates::Scope,
    env: &BTreeMap<String, muru_config::EnvValue>,
    project: &Path,
    places: &Places,
    secret: &dyn Fn(&str) -> String,
) -> Result<EnvRead, String> {
    let specs = env
        .iter()
        .map(|(name, value)| muru_controller::config::env_spec_from_table(scope, name, value))
        .collect::<Result<Vec<_>, _>>()?;

    let values = muru_controller::commands::values_without_stores(&specs, project, places, secret)?;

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
/// with `mode`, the static directory, and the directory of each named
/// place that asks for it, a missing one that does not being refused.
pub fn make(places: &Places, mode: u32) -> anyhow::Result<()> {
    if let Some(dirs) = &places.data {
        muru_controller::places::make_data(dirs, None, mode).map_err(anyhow::Error::msg)?;
    }

    if let Some(dir) = &places.static_dir {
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

    if let Some(dir) = &places.static_dir {
        lines.push(format!("static   {}", shown(dir)));
    }

    // Issue 1030: each named place, lined up by the longest name.

    let width = places.named.keys().map(String::len).max().unwrap_or(0);

    for (name, place) in &places.named {
        lines.push(format!("place {name:width$}  {}", shown(&place.path)));
    }

    lines
}

/// A static entry's directory, resolved against the places: a relative
/// path from the project, `media:` and `static:` from what they name,
/// with which of the two it was.
pub fn static_directory(
    dir: &str,
    project: &Path,
    places: &Places,
) -> anyhow::Result<(PathBuf, Option<Within>)> {
    let place = Place::parse_in(dir, Some(project)).map_err(anyhow::Error::msg)?;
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

/// A command's places when it runs on its own, through no run or serve
/// (section 9.12): serve's variables, `MURU_SERVE_DATA_DIR` and the
/// rest, when they name a data directory or a static directory, else
/// where a development run of the project keeps them, with the data
/// directory its run table names, `data_dir` (issue 859).
pub fn for_command(
    project: &Path,
    name: &str,
    data_dir: Option<&Path>,
    read: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Places> {
    let serve = ServeDirs {
        data: read("MURU_SERVE_DATA_DIR"),
        media: read("MURU_SERVE_MEDIA_DIR"),
        uploads: read("MURU_SERVE_UPLOADS_DIR"),
        static_dir: read("MURU_SERVE_STATIC_DIR"),
    };
    let run = for_run(project, name, data_dir);
    let named = for_serve(project, &serve)?;

    Ok(Places {
        data: if serve.data.is_some() {
            named.data
        } else {
            run.data
        },
        static_dir: if serve.static_dir.is_some() {
            named.static_dir
        } else {
            run.static_dir
        },
        ..Places::default()
    })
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
    fn a_command_on_its_own_uses_the_runs_places_unless_serves_variables_name_others() {
        let project = tempfile::tempdir().unwrap();
        let run = for_run(project.path(), "shop", None);
        assert_eq!(
            for_command(project.path(), "shop", None, |_| None).unwrap(),
            run
        );

        // Issue 859: the run table's data directory, as the run takes it.

        let moved = for_command(project.path(), "shop", Some(Path::new("data")), |_| None).unwrap();
        assert_eq!(
            moved,
            for_run(project.path(), "shop", Some(Path::new("data")))
        );
        assert_eq!(moved.data.unwrap().data, project.path().join("data"));

        let named = for_command(project.path(), "shop", Some(Path::new("data")), |name| {
            (name == "MURU_SERVE_DATA_DIR").then(|| "/data".to_owned())
        })
        .unwrap();
        assert_eq!(named.data.unwrap().data, Path::new("/data"));
        assert_eq!(named.static_dir, run.static_dir);
    }
}
