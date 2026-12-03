//! `muructl project show` (section 13.15, issue 1146): a project's
//! settings as Muru reads them, with no daemon and nothing started, for
//! a tool that works on a project before it is deployed.
//!
//! What it prints is the project's alone: the file that was read, and
//! the settings a release takes from the source, apart from the `run`,
//! `serve` and `pack` tables, which only `muructl run`, `muructl serve`
//! and `muructl source` read. `muru.local.toml` is one developer's and
//! is named, never read.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum ProjectCommand {
    /// Print a project's settings as Muru reads them: the file they are
    /// in, the settings a release takes from the source, and the run and
    /// serve tables apart. Needs no daemon and starts nothing.
    Show(ShowArgs),
}

/// What `muructl project show` takes.
#[derive(Args)]
pub struct ShowArgs {
    /// The project's directory (default: the current directory).
    #[arg(value_name = "DIR")]
    dir: Option<PathBuf>,

    /// Print the settings as one JSON document.
    #[arg(long)]
    json: bool,
}

/// A project's settings as `muructl project show --json` prints them.
#[derive(Debug, serde::Serialize)]
pub struct Shown {
    /// The project's directory, as an absolute path.
    project: PathBuf,
    /// The file the settings were read from.
    file: PathBuf,
    /// The table of the file that holds them: `tool.muru` in a
    /// pyproject.toml, and empty for a muru.toml, whose top level they
    /// are.
    table: &'static str,
    /// The application the project deploys as when nothing names one.
    app: Option<String>,
    /// The settings a release takes from the source: every key the file
    /// sets, apart from the run and serve tables.
    settings: serde_json::Map<String, serde_json::Value>,
    /// The run table, which only `muructl run` reads.
    run: serde_json::Value,
    /// The serve table, which only `muructl serve` reads.
    serve: serde_json::Value,
    /// The pack table, which only `muructl source` reads.
    pack: serde_json::Value,
    /// The project's muru.local.toml, when it has one. It is one
    /// developer's, and no release takes anything from it.
    local_file: Option<PathBuf>,
    /// What else is to be known of how the settings were read.
    notes: Vec<String>,
}

/// The tables of a project's settings that belong to one command, not
/// to a release.
const COMMAND_TABLES: [&str; 3] = ["run", "serve", "pack"];

/// Read the project in `dir` as Muru reads it.
pub fn read(dir: &Path) -> anyhow::Result<Shown> {
    let project = std::path::absolute(dir).with_context(|| format!("finding {}", dir.display()))?;

    anyhow::ensure!(project.is_dir(), "{} is not a directory", dir.display());

    let (file, table) = muru_config::load_project(&project)?.with_context(|| {
        format!(
            "{} is not a project: it has no muru.toml, and no pyproject.toml with a [tool.muru] \
             table",
            project.display()
        )
    })?;

    // Every key the file sets, as Muru names them. A key it does not set
    // is absent, since its default depends on what runs the release.

    let serde_json::Value::Object(mut settings) = serde_json::to_value(&table)? else {
        anyhow::bail!("the project's settings are not a table");
    };

    settings.retain(|_, value| !value.is_null());

    let [run, serve, pack] = COMMAND_TABLES.map(|name| {
        settings
            .remove(name)
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()))
    });

    let in_pyproject = file
        .file_name()
        .is_some_and(|name| name == "pyproject.toml");
    let local_file = Some(project.join(muru_config::LOCAL_FILE)).filter(|path| path.is_file());

    Ok(Shown {
        app: crate::open::project_app(&project),
        table: if in_pyproject { "tool.muru" } else { "" },
        notes: crate::passed_over_note(&project).into_iter().collect(),
        project,
        file,
        settings,
        run,
        serve,
        pack,
        local_file,
    })
}

/// The settings as text: the file they came from, then the keys in the
/// form of a muru.toml, the run and serve tables included as the file
/// has them.
fn render(shown: &Shown) -> anyhow::Result<String> {
    let mut out = format!(
        "# The project's settings, from {}.\n",
        crate::print_config::table_name(Some(&shown.file), "")
    );

    for note in &shown.notes {
        out.push_str(&format!("# {note}\n"));
    }

    if let Some(app) = &shown.app {
        out.push_str(&format!("# The project's application is {app}.\n"));
    }

    if let Some(local) = &shown.local_file {
        out.push_str(&format!(
            "# {} is this machine's own, and is not shown.\n",
            local.display()
        ));
    }

    let mut document = shown.settings.clone();

    for (name, table) in [
        ("run", &shown.run),
        ("serve", &shown.serve),
        ("pack", &shown.pack),
    ] {
        if table.as_object().is_some_and(|table| !table.is_empty()) {
            document.insert(name.to_owned(), table.clone());
        }
    }

    let text = toml::to_string(&document).context("writing the settings as TOML")?;

    if !text.is_empty() {
        out.push('\n');
        out.push_str(&text);
    }

    Ok(out)
}

/// `muructl project show`.
pub fn show(args: &ShowArgs) -> anyhow::Result<()> {
    let shown = read(args.dir.as_deref().unwrap_or(Path::new(".")))?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&shown)?);
    } else {
        print!("{}", render(&shown)?);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("muructl-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn the_releases_settings_are_apart_from_the_run_and_serve_tables() {
        let dir = scratch("apart");
        std::fs::write(
            dir.join("pyproject.toml"),
            "[project]\nname = 'shop'\n\n[tool.muru]\nentrypoint = 'shop.wsgi:application'\n\
             python = '3.13'\nimport_report = false\n\n[tool.muru.run]\nport = 9000\n\n\
             [tool.muru.commands.migrate]\nrun = ['python', 'manage.py', 'migrate']\n",
        )
        .unwrap();
        std::fs::write(dir.join("muru.local.toml"), "[run]\nport = 9100\n").unwrap();

        let shown = read(&dir).unwrap();
        let document = serde_json::to_value(&shown).unwrap();

        assert_eq!(
            shown.file,
            std::path::absolute(&dir).unwrap().join("pyproject.toml")
        );
        assert_eq!(document["table"], "tool.muru");
        assert_eq!(document["app"], "shop");
        assert_eq!(document["settings"]["entrypoint"], "shop.wsgi:application");
        assert_eq!(document["settings"]["python"], "3.13");
        assert_eq!(document["settings"]["import_report"], false);
        assert_eq!(
            document["settings"]["commands"]["migrate"]["run"][2],
            "migrate"
        );
        assert!(document["settings"].get("run").is_none());
        assert!(document["settings"].get("processes").is_none());
        assert_eq!(document["run"]["port"], 9000);
        assert_eq!(document["serve"], serde_json::json!({}));
        assert!(
            document["local_file"]
                .as_str()
                .unwrap()
                .ends_with("muru.local.toml")
        );

        // The text is the settings as a muru.toml would hold them.

        let text = render(&shown).unwrap();
        assert!(text.starts_with("# The project's settings, from [tool.muru] in "));
        let parsed = muru_config::parse_muru_toml(&text).unwrap();
        assert!(parsed.run.unwrap().port.is_some());

        // A muru.toml is read in place of the table, and says so.

        std::fs::write(dir.join("muru.toml"), "entrypoint = 'other:app'\n").unwrap();
        let shown = read(&dir).unwrap();

        assert_eq!(shown.table, "");
        assert_eq!(shown.settings["entrypoint"], "other:app");
        assert_eq!(shown.notes.len(), 1);

        std::fs::write(dir.join("muru.toml"), "no_such_key = 1\n").unwrap();
        assert!(read(&dir).unwrap_err().to_string().contains("no_such_key"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_that_is_not_a_project_is_refused() {
        let dir = scratch("none");
        let error = read(&dir).unwrap_err().to_string();
        assert!(error.contains("is not a project"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
