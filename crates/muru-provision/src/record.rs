//! The build record (design specification section 8.2, issue 1105):
//! `muru.build.toml` at the top of an environment, beside `pyvenv.cfg`,
//! which `muructl build` and the daemon's release builds write last. It
//! holds facts about the build and never a setting: the flavour, the
//! muructl that built it, the lock it was built from and where the
//! runtime library was put. muructl reads it for a command run on its
//! own, which takes `muructl serve`'s way in a deployment build, and for
//! the runtime library's directory.

use std::path::{Path, PathBuf};

/// The record's name, at the top of the environment.
pub const FILE: &str = "muru.build.toml";

/// The line the record starts with, saying what it is.
const HEADER: &str = "# Written by muructl build; read by muructl. Not a settings file.\n";

/// A build's flavour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `--deployment`: no dev group, no source builds, bytecode compiled.
    Deployment,
    /// The default: what a developer works in.
    Development,
}

/// What a build records of itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    /// The flavour.
    pub kind: Kind,
    /// The muructl that built it, as PyPI spells its version.
    pub muructl: String,
    /// The lock it was built from, as `sha256:` and the hex digest.
    pub lock: String,
    /// Where the runtime library was put, when the build put it in a
    /// directory of its own (`--runtime-dir`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_dir: Option<PathBuf>,
}

impl Record {
    /// The record of a build of `project` by `muructl`, the version as
    /// PyPI spells it, with the runtime library in `runtime_dir`, made
    /// absolute.
    pub fn new(kind: Kind, muructl: &str, project: &Path, runtime_dir: Option<&Path>) -> Self {
        Self {
            kind,
            muructl: muructl.to_owned(),
            lock: lock_hash(project).unwrap_or_default(),
            runtime_dir: runtime_dir
                .map(|dir| std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())),
        }
    }

    /// Whether it is a deployment build's.
    pub fn deployment(&self) -> bool {
        self.kind == Kind::Deployment
    }

    /// Write the record at the top of `environment`, in place of one
    /// there, through a file beside it renamed into place.
    pub fn write(&self, environment: &Path) -> std::io::Result<()> {
        let body = toml::to_string(self).map_err(std::io::Error::other)?;
        let path = path(environment);
        let partial = environment.join(format!(".{FILE}.{}", std::process::id()));

        std::fs::write(&partial, format!("{HEADER}{body}"))?;
        std::fs::rename(&partial, &path)
    }

    /// The record at the top of `environment`, if there is one. One that
    /// cannot be read is an error naming the file.
    pub fn read(environment: &Path) -> Result<Option<Self>, String> {
        let path = path(environment);

        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("reading {}: {error}", path.display())),
        };

        toml::from_str(&text)
            .map(Some)
            .map_err(|error| format!("{} is not a build record: {error}", path.display()))
    }
}

/// Where the record of `environment` is.
pub fn path(environment: &Path) -> PathBuf {
    environment.join(FILE)
}

/// The project's lock as the record names it: `sha256:` and the hex
/// digest of `uv.lock`.
pub fn lock_hash(project: &Path) -> Option<String> {
    let bytes = std::fs::read(project.join(crate::build::LOCK_FILE)).ok()?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);

    let hex: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    Some(format!("sha256:{hex}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_written_and_read_in_both_flavours() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("uv.lock"), "version = 1\n").unwrap();
        let environment = tempfile::tempdir().unwrap();

        assert_eq!(Record::read(environment.path()).unwrap(), None);

        let deployment = Record::new(
            Kind::Deployment,
            "1.0.0",
            project.path(),
            Some(Path::new("/opt/muru")),
        );
        deployment.write(environment.path()).unwrap();

        let text = std::fs::read_to_string(environment.path().join(FILE)).unwrap();
        assert!(text.starts_with(HEADER), "{text}");
        assert!(text.contains("kind = \"deployment\"\n"), "{text}");
        assert!(text.contains("muructl = \"1.0.0\"\n"), "{text}");
        assert!(text.contains("runtime_dir = \"/opt/muru\"\n"), "{text}");
        assert!(text.contains("lock = \"sha256:"), "{text}");
        assert_eq!(deployment.lock.len(), "sha256:".len() + 64);

        let read = Record::read(environment.path()).unwrap().unwrap();
        assert_eq!(read, deployment);
        assert!(read.deployment());

        // A development build's, written over it, with no runtime
        // directory of its own.

        let development = Record::new(Kind::Development, "1.0.0", project.path(), None);
        development.write(environment.path()).unwrap();

        let read = Record::read(environment.path()).unwrap().unwrap();
        assert_eq!(read.kind, Kind::Development);
        assert!(!read.deployment());
        assert_eq!(read.runtime_dir, None);

        let text = std::fs::read_to_string(environment.path().join(FILE)).unwrap();
        assert!(!text.contains("runtime_dir"), "{text}");

        // Nothing but the record is left beside it.

        let names: Vec<String> = std::fs::read_dir(environment.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [FILE]);

        // A file that is not a record is said to be none, by its path.

        std::fs::write(environment.path().join(FILE), "kind = 'nightly'\n").unwrap();
        let error = Record::read(environment.path()).unwrap_err();
        assert!(error.contains("is not a build record"), "{error}");
        assert!(error.contains(FILE), "{error}");
    }

    #[test]
    fn a_relative_runtime_directory_is_recorded_absolute() {
        let project = tempfile::tempdir().unwrap();
        let record = Record::new(
            Kind::Deployment,
            "1.0.0",
            project.path(),
            Some(Path::new("runtime")),
        );

        assert!(record.runtime_dir.unwrap().is_absolute());
        assert_eq!(record.lock, "");
    }
}
