//! What names an interpreter (design specification section 8.1): a path,
//! or a request in uv's syntax from one of the sources a project has, in
//! their order.

use std::path::{Path, PathBuf};

use crate::specifier::{SpecifierSet, Version};

/// A path or a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Python {
    /// An interpreter to use as it is.
    Path(PathBuf),
    /// A version request in uv's syntax: `3.13`, `3.14t`, `>=3.12`,
    /// `cpython@3.13`.
    Request(String),
}

impl Python {
    /// Read a `--python` value or a `python` key. A value with a directory
    /// separator, or that starts with `.` or `~`, is a path, and a
    /// relative one is the project's. Anything else is a request, which uv
    /// parses: a version, or a name such as `python3.13` that is looked up
    /// on PATH. A name with no directory in it is never a path, whatever
    /// files the directory the command runs in holds (issue 1166); a file
    /// of the project is written `./NAME`.
    pub fn parse(text: &str, project: &Path) -> Self {
        let text = text.trim();

        if text.contains('/') || text.starts_with('.') || text.starts_with('~') {
            let path = PathBuf::from(text);

            return Python::Path(if path.is_absolute() {
                path
            } else {
                project.join(path)
            });
        }

        Python::Request(text.to_owned())
    }
}

/// A request as it is given to uv (issue 1113): a version, or a
/// specifier set, alone or after `cpython` or `cpython@`, that names no
/// build asks for the build with the GIL, which uv would otherwise choose
/// between by patch release alone. `3.15` is given as `3.15+gil` and
/// `>=3.12` as `>=3.12+gil`, while `3.14t`, `3.14+freethreaded`, a name
/// alone such as `cpython`, `pypy@3.10`, an executable name, and a
/// specifier with a wildcard, which uv reads as an executable name once a
/// variant follows it, are given as they are.
pub fn for_uv(request: &str) -> String {
    let text = request.trim();

    let version = text
        .strip_prefix("cpython@")
        .or_else(|| text.strip_prefix("cpython"))
        .unwrap_or(text);

    let plain = version.chars().any(|c| c.is_ascii_digit())
        && version.chars().all(|c| {
            c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '<' | '>' | '=' | '~' | '!')
        });

    if plain {
        format!("{text}+gil")
    } else {
        text.to_owned()
    }
}

/// Where a request came from, highest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// `--python` on the command line.
    Flag,
    /// `python` in `[tool.muru]`.
    Table,
    /// The project's `.python-version` file, uv's own pin.
    VersionFile,
    /// `requires-python` in `[project]`, used to choose only when nothing
    /// else does.
    RequiresPython,
}

impl Source {
    /// How the source is named to a user.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Flag => "--python",
            Source::Table => "python in [tool.muru]",
            Source::VersionFile => ".python-version",
            Source::RequiresPython => "requires-python",
        }
    }
}

/// A request and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The request, in uv's syntax.
    pub text: String,
    /// Its source.
    pub source: Source,
}

impl Request {
    /// The version the request names outright, when it does: `3.13`,
    /// `3.14t` and `cpython@3.13.2` name one, `>=3.12` does not.
    pub fn version(&self) -> Option<Version> {
        let text = self.text.rsplit('@').next().unwrap_or(&self.text);

        if text.starts_with(|c: char| c.is_ascii_digit()) {
            Version::parse(text)
        } else {
            None
        }
    }
}

/// The requests a project makes, in order, and its `requires-python`
/// constraint: `flag` is `--python` when it is not a path, `table` the
/// `python` key, and the project directory holds `.python-version` and
/// `pyproject.toml`.
pub fn requests(
    flag: Option<&str>,
    table: Option<&str>,
    project: &Path,
) -> (Vec<Request>, Option<SpecifierSet>) {
    let mut found = Vec::new();

    if let Some(text) = flag {
        found.push(Request {
            text: text.to_owned(),
            source: Source::Flag,
        });
    }

    if let Some(text) = table {
        found.push(Request {
            text: text.to_owned(),
            source: Source::Table,
        });
    }

    if let Some(text) = version_file(project) {
        found.push(Request {
            text,
            source: Source::VersionFile,
        });
    }

    let requires = requires_python(project);

    if let Some(requires) = &requires {
        found.push(Request {
            text: requires.to_string(),
            source: Source::RequiresPython,
        });
    }

    (found, requires)
}

/// The first pin in the project's `.python-version`, if any.
pub fn version_file(project: &Path) -> Option<String> {
    let text = std::fs::read_to_string(project.join(".python-version")).ok()?;

    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
}

/// `requires-python` from the project's `pyproject.toml`, if it has one
/// that parses; an unparsable one is ignored here and reported by the
/// tools that own it.
pub fn requires_python(project: &Path) -> Option<SpecifierSet> {
    #[derive(serde::Deserialize)]
    struct PyProject {
        #[serde(default)]
        project: Option<ProjectTable>,
    }

    #[derive(serde::Deserialize)]
    struct ProjectTable {
        #[serde(default, rename = "requires-python")]
        requires_python: Option<String>,
    }

    let text = std::fs::read_to_string(project.join("pyproject.toml")).ok()?;
    let parsed: PyProject = toml::from_str(&text).ok()?;
    let requirement = parsed.project?.requires_python?;
    SpecifierSet::parse(&requirement).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_naming_no_build_asks_uv_for_the_build_with_the_gil() {
        for (given, sent) in [
            ("3.15", "3.15+gil"),
            ("3", "3+gil"),
            (">=3.12", ">=3.12+gil"),
            (">=3.12, <3.16", ">=3.12, <3.16+gil"),
            ("~=3.14", "~=3.14+gil"),
            ("cpython@3.13", "cpython@3.13+gil"),
            ("cpython3.13", "cpython3.13+gil"),
            (" 3.13 ", "3.13+gil"),
            ("3.14t", "3.14t"),
            ("cpython@3.14t", "cpython@3.14t"),
            ("3.14+freethreaded", "3.14+freethreaded"),
            ("3.15+gil", "3.15+gil"),
            ("cpython", "cpython"),
            ("pypy@3.10", "pypy@3.10"),
            ("python3", "python3"),
            ("==3.15.*", "==3.15.*"),
            ("any", "any"),
        ] {
            assert_eq!(for_uv(given), sent, "{given}");
        }
    }

    #[test]
    fn paths_and_requests_are_told_apart() {
        let project = Path::new("/srv/shop");
        assert_eq!(
            Python::parse("3.13", project),
            Python::Request("3.13".to_owned())
        );
        assert_eq!(
            Python::parse(">=3.12", project),
            Python::Request(">=3.12".to_owned())
        );
        assert_eq!(
            Python::parse("cpython@3.14t", project),
            Python::Request("cpython@3.14t".to_owned())
        );
        assert_eq!(
            Python::parse(".venv/bin/python", project),
            Python::Path(PathBuf::from("/srv/shop/.venv/bin/python"))
        );
        assert_eq!(
            Python::parse("/usr/bin/python3", project),
            Python::Path(PathBuf::from("/usr/bin/python3"))
        );
        assert_eq!(
            Python::parse("python3", project),
            Python::Request("python3".to_owned())
        );
        assert_eq!(
            Python::parse("./python3", project),
            Python::Path(PathBuf::from("/srv/shop/./python3"))
        );

        // Issue 1166: a name alone is a request even when a file of that
        // name is in the directory the test runs in, as Cargo.toml is.

        assert!(Path::new("Cargo.toml").is_file());
        assert_eq!(
            Python::parse("Cargo.toml", project),
            Python::Request("Cargo.toml".to_owned())
        );
    }

    #[test]
    fn requests_come_in_source_order_with_the_constraint_last() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = 'shop'\nrequires-python = '>=3.12'\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".python-version"), "# pinned\n3.13\n").unwrap();

        let (found, requires) = requests(Some("3.14"), Some("3.13t"), dir.path());
        let texts: Vec<(&str, Source)> = found
            .iter()
            .map(|request| (request.text.as_str(), request.source))
            .collect();

        assert_eq!(
            texts,
            vec![
                ("3.14", Source::Flag),
                ("3.13t", Source::Table),
                ("3.13", Source::VersionFile),
                (">=3.12", Source::RequiresPython),
            ]
        );
        assert_eq!(requires.unwrap().to_string(), ">=3.12");
        assert_eq!(found[1].version(), Version::parse("3.13"));
        assert_eq!(found[3].version(), None);
    }

    #[test]
    fn a_project_without_files_makes_no_requests() {
        let dir = tempfile::tempdir().unwrap();
        let (found, requires) = requests(None, None, dir.path());

        assert!(found.is_empty());
        assert!(requires.is_none());
    }
}
