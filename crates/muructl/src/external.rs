//! External commands (section 13.14, ADR 0104): `muructl NAME`, for a
//! NAME muructl does not have, runs an executable called `muructl-NAME`,
//! so a tool built on Muru is one of muructl's commands.
//!
//! The executable is looked for beside the muructl that was run, then in
//! the directories of `PATH`. It takes muructl's place (an exec), so its
//! standard streams, the signals sent to it and its exit status are its
//! own, and muructl adds nothing. A command of muructl's own always
//! wins: the lookup is made only for a name muructl does not have.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};

/// What an external command's executable is named before the command's
/// own name.
const PREFIX: &str = "muructl-";

/// The variable an external command finds the muructl that ran it in.
pub const MURUCTL_VARIABLE: &str = "MURUCTL";

/// The variable holding that muructl's version, as `muructl --version`
/// prints it.
pub const VERSION_VARIABLE: &str = "MURUCTL_VERSION";

/// The variable holding the project's directory, when the directory the
/// command was run in is a project.
pub const PROJECT_VARIABLE: &str = "MURU_PROJECT";

/// The variable holding the project's settings file.
pub const PROJECT_FILE_VARIABLE: &str = "MURU_PROJECT_FILE";

/// The names no external command can have, since the file a command
/// keeps its settings in beside a `muru.toml`, `muru.NAME.toml`, would
/// be one of Muru's own: `muru.local.toml`. (`muru.deploy.toml` is the
/// other, and `deploy` is a command of muructl's.)
const RESERVED: [&str; 1] = ["local"];

/// Whether `name` can be an external command's: letters, digits, `-` and
/// `_`, starting with a letter or a digit, so that it is one word of a
/// command line and one part of a file name, and not a reserved name.
fn is_name(name: &str) -> bool {
    !RESERVED.contains(&name)
        && name.starts_with(|first: char| first.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether `path` is a file this user may execute.
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The directories an external command is looked for in, in order: the
/// directory of the muructl that was run, the directory of the file it
/// is a symbolic link to when it is one (as a tool installed into an
/// environment and linked onto `PATH` is), then the directories of
/// `path`, the value of `PATH`.
fn directories(muructl: Option<&Path>, path: Option<&OsStr>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();

    let mut add = |directory: PathBuf| {
        if !directory.as_os_str().is_empty() && !found.contains(&directory) {
            found.push(directory);
        }
    };

    if let Some(muructl) = muructl {
        let linked = std::fs::canonicalize(muructl).ok();

        for executable in std::iter::once(muructl).chain(linked.as_deref()) {
            if let Some(directory) = executable.parent() {
                add(directory.to_path_buf());
            }
        }
    }

    for directory in path.map(std::env::split_paths).into_iter().flatten() {
        add(directory);
    }

    found
}

/// The executable `muructl NAME` runs, when there is one.
fn find_in(name: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    if !is_name(name) {
        return None;
    }

    directories
        .iter()
        .map(|directory| directory.join(format!("{PREFIX}{name}")))
        .find(|candidate| is_executable(candidate))
}

/// Every external command in `directories`, by name, each with the
/// executable that would run: the first found, in the order of the
/// lookup. `own` holds the names muructl has itself, which are left out.
fn list_in(directories: &[PathBuf], own: &[String]) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();

    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };

        // A directory lists in no particular order, and one name is
        // there once, so the order within it does not matter.

        for entry in entries.flatten() {
            let file_name = entry.file_name();

            let Some(name) = file_name
                .to_str()
                .and_then(|file_name| file_name.strip_prefix(PREFIX))
            else {
                continue;
            };

            if !is_name(name) || own.iter().any(|own| own == name) || found.contains_key(name) {
                continue;
            }

            if is_executable(&entry.path()) {
                found.insert(name.to_owned(), entry.path());
            }
        }
    }

    found
}

/// The names muructl has itself: each command's name and its aliases,
/// and `help`.
fn own_names(command: &clap::Command) -> Vec<String> {
    command
        .get_subcommands()
        .flat_map(|sub| {
            std::iter::once(sub.get_name().to_owned())
                .chain(sub.get_all_aliases().map(str::to_owned))
        })
        .chain(["help".to_owned()])
        .collect()
}

/// The directories of this process's lookup.
fn lookup() -> Vec<PathBuf> {
    directories(
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

/// The names of the external commands found, in order: what `muructl
/// help` lists, and what a shell completes as a first word.
pub fn names(command: &clap::Command) -> Vec<String> {
    list_in(&lookup(), &own_names(command))
        .into_keys()
        .collect()
}

/// The project's settings file in `directory`, when it is a project as
/// muructl finds one: a `muru.toml`, or a `pyproject.toml` with a
/// `[tool.muru]` table. The file is not checked beyond that, so an
/// external command is told of a project whose settings have a mistake,
/// which the command it runs next reports.
fn project_file(directory: &Path) -> Option<PathBuf> {
    for name in muru_config::PROJECT_FILES {
        let path = directory.join(name);

        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };

        if name == "muru.toml" {
            return Some(path);
        }

        let has_table = text.parse::<toml::Table>().is_ok_and(|document| {
            document
                .get("tool")
                .and_then(|tool| tool.get("muru"))
                .is_some()
        });

        if has_table {
            return Some(path);
        }
    }

    None
}

/// What an external command is told in its environment, as the names and
/// values to set and the names to remove: the muructl that ran it, its
/// version, and the project the command was run in when there is one. A
/// project variable inherited from elsewhere is removed when this
/// directory is not a project, so it never names another's.
fn environment(
    muructl: Option<&Path>,
    directory: Option<&Path>,
) -> (Vec<(&'static str, OsString)>, Vec<&'static str>) {
    let mut set: Vec<(&'static str, OsString)> = Vec::new();
    let mut remove = Vec::new();

    match muructl {
        Some(muructl) => set.push((MURUCTL_VARIABLE, muructl.into())),
        None => remove.push(MURUCTL_VARIABLE),
    }

    set.push((VERSION_VARIABLE, env!("CARGO_PKG_VERSION").into()));

    match directory.and_then(|directory| Some((directory, project_file(directory)?))) {
        Some((directory, file)) => {
            set.push((PROJECT_VARIABLE, directory.into()));
            set.push((PROJECT_FILE_VARIABLE, file.into()));
        }
        None => remove.extend([PROJECT_VARIABLE, PROJECT_FILE_VARIABLE]),
    }

    (set, remove)
}

/// Replace this process with `executable`, given `arguments` and what an
/// external command is told. Returns only when the exec fails.
fn exec(executable: &Path, arguments: &[OsString]) -> anyhow::Error {
    let muructl = std::env::current_exe().ok();
    let directory = std::env::current_dir().ok();
    let (set, remove) = environment(muructl.as_deref(), directory.as_deref());

    let mut command = std::process::Command::new(executable);
    command.args(arguments).envs(set);

    for name in remove {
        command.env_remove(name);
    }

    anyhow::Error::new(command.exec()).context(format!("running {}", executable.display()))
}

/// Run the external command the command line names, if it names one:
/// `muructl NAME ...` for a NAME muructl does not have, or `muructl help
/// NAME`, which is `muructl NAME --help`. Returns None when the command
/// line is muructl's own to answer, which includes a NAME nothing is
/// found for, and the error when the executable could not be run; when
/// it could, this process has become it and nothing returns.
pub fn dispatch(command: &clap::Command, argv: &[OsString]) -> Option<anyhow::Error> {
    let first = argv.get(1)?.to_str()?;
    let own = own_names(command);

    let (name, arguments): (&str, Vec<OsString>) = if first == "help" {
        let name = argv.get(2)?.to_str()?;
        (name, vec!["--help".into()])
    } else {
        (first, argv[2..].to_vec())
    };

    if name.starts_with('-') || own.iter().any(|own| own == name) {
        return None;
    }

    let executable = find_in(name, &lookup())?;
    Some(exec(&executable, &arguments))
}

/// Whether the command line asks for muructl's own help, or is one clap
/// answers with it: no arguments, `help`, `--help` or `-h` alone.
fn asks_for_help(argv: &[OsString]) -> bool {
    match argv {
        [_] => true,
        [_, only] => matches!(only.as_bytes(), b"help" | b"--help" | b"-h"),
        _ => false,
    }
}

/// The part of muructl's help that lists the external commands found.
fn help_section(found: &BTreeMap<String, PathBuf>) -> String {
    let width = found.keys().map(String::len).max().unwrap_or(0);
    let mut section = String::from("External commands:\n");

    for (name, executable) in found {
        section.push_str(&format!("  {name:width$}  {}\n", executable.display()));
    }

    section.trim_end().to_owned()
}

/// muructl's command line definition with the external commands found
/// added where the command line needs them: listed below muructl's own
/// in its help, and known by name, hidden, when the command line names
/// a command muructl does not have and nothing was found to run, so
/// that the error's suggestion of a near name counts them. Any other
/// command line gets the definition as it is, and nothing is looked for.
pub fn with_external(command: clap::Command, argv: &[OsString]) -> clap::Command {
    let own = own_names(&command);

    let unknown = argv
        .get(1)
        .and_then(|first| first.to_str())
        .is_some_and(|first| !first.starts_with('-') && !own.iter().any(|own| own == first));

    if !unknown && !asks_for_help(argv) {
        return command;
    }

    let found = list_in(&lookup(), &own);

    if found.is_empty() {
        return command;
    }

    // clap keeps a command's name for the life of the process, which
    // here ends with the error this is built for.

    if unknown {
        return found.into_keys().fold(command, |command, name| {
            let name: &'static str = name.leak();
            command.subcommand(clap::Command::new(name).hide(true))
        });
    }

    command.after_help(help_section(&found))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of its own for a test, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("muructl-external-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// A file in the directory with the given mode.
        fn file(&self, relative: &str, mode: u32) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_directory_beside_muructl_comes_before_path() {
        let scratch = Scratch::new("order");
        let muructl = scratch.file("venv/bin/muructl", 0o755);
        let beside = scratch.file("venv/bin/muructl-hosting", 0o755);
        let on_path = scratch.file("bin/muructl-hosting", 0o755);
        let only_on_path = scratch.file("bin/muructl-other", 0o755);
        scratch.file("bin/muructl-data-file", 0o644);
        scratch.file("bin/muructl-local", 0o755);

        let path =
            std::env::join_paths([scratch.0.join("bin"), scratch.0.join("venv/bin")]).unwrap();
        let directories = directories(Some(&muructl), Some(&path));

        assert_eq!(directories[0], scratch.0.join("venv/bin"));
        assert_eq!(find_in("hosting", &directories), Some(beside.clone()));
        assert_eq!(find_in("other", &directories), Some(only_on_path.clone()));
        assert_eq!(find_in("data-file", &directories), None);
        assert_eq!(find_in("missing", &directories), None);
        assert_eq!(find_in("local", &directories), None);
        assert_eq!(find_in("../bin/muructl-other", &directories), None);

        // Without muructl's own directory, PATH decides.

        let directories = super::directories(None, Some(&path));
        assert_eq!(find_in("hosting", &directories), Some(on_path));

        // The list has each name once, with the executable that would
        // run, and none of muructl's own names.

        let directories = super::directories(Some(&muructl), Some(&path));
        scratch.file("bin/muructl-deploy", 0o755);
        let listed = list_in(&directories, &["deploy".to_owned()]);

        assert_eq!(
            listed.into_iter().collect::<Vec<_>>(),
            vec![
                ("hosting".to_owned(), beside),
                ("other".to_owned(), only_on_path)
            ]
        );
    }

    #[test]
    fn a_linked_muructl_looks_beside_the_file_it_links_to() {
        let scratch = Scratch::new("linked");
        let muructl = scratch.file("tools/muru/bin/muructl", 0o755);
        let plugin = scratch.file("tools/muru/bin/muructl-hosting", 0o755);
        std::fs::create_dir_all(scratch.0.join("bin")).unwrap();
        let link = scratch.0.join("bin/muructl");
        std::os::unix::fs::symlink(&muructl, &link).unwrap();

        let directories = directories(Some(&link), None);

        assert_eq!(directories[0], scratch.0.join("bin"));
        assert_eq!(
            find_in("hosting", &directories).map(|found| std::fs::canonicalize(found).unwrap()),
            Some(std::fs::canonicalize(plugin).unwrap())
        );
    }

    #[test]
    fn the_environment_names_muructl_and_the_project() {
        let scratch = Scratch::new("environment");
        let muructl = Path::new("/opt/muru/bin/muructl");

        // No project file: the project variables are removed.

        let (set, remove) = environment(Some(muructl), Some(&scratch.0));

        assert_eq!(
            set,
            vec![
                (MURUCTL_VARIABLE, OsString::from(muructl)),
                (VERSION_VARIABLE, env!("CARGO_PKG_VERSION").into()),
            ]
        );
        assert_eq!(remove, vec![PROJECT_VARIABLE, PROJECT_FILE_VARIABLE]);

        // A pyproject.toml is a project only with Muru's table.

        std::fs::write(
            scratch.0.join("pyproject.toml"),
            "[project]\nname = 'shop'\n",
        )
        .unwrap();
        assert_eq!(project_file(&scratch.0), None);

        std::fs::write(
            scratch.0.join("pyproject.toml"),
            "[tool.muru]\nentrypoint = 'shop:app'\n",
        )
        .unwrap();
        assert_eq!(
            project_file(&scratch.0),
            Some(scratch.0.join("pyproject.toml"))
        );

        // A muru.toml is used in place of the table, as muructl reads it.

        std::fs::write(scratch.0.join("muru.toml"), "entrypoint = 'shop:app'\n").unwrap();
        let (set, remove) = environment(Some(muructl), Some(&scratch.0));

        assert!(remove.is_empty());
        assert_eq!(
            set[2..],
            [
                (PROJECT_VARIABLE, OsString::from(&scratch.0)),
                (
                    PROJECT_FILE_VARIABLE,
                    OsString::from(scratch.0.join("muru.toml"))
                ),
            ]
        );
    }

    #[test]
    fn only_the_top_level_help_lists_external_commands() {
        let line = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();

        assert!(asks_for_help(&line(&["muructl"])));
        assert!(asks_for_help(&line(&["muructl", "help"])));
        assert!(asks_for_help(&line(&["muructl", "--help"])));
        assert!(asks_for_help(&line(&["muructl", "-h"])));
        assert!(!asks_for_help(&line(&["muructl", "help", "run"])));
        assert!(!asks_for_help(&line(&["muructl", "run", "--help"])));

        let found = BTreeMap::from([
            (
                "hosting".to_owned(),
                PathBuf::from("/venv/bin/muructl-hosting"),
            ),
            ("x".to_owned(), PathBuf::from("/usr/local/bin/muructl-x")),
        ]);

        assert_eq!(
            help_section(&found),
            "External commands:\n  hosting  /venv/bin/muructl-hosting\n  x        /usr/local/bin/muructl-x"
        );
    }
}
