//! The user cache directory (design specification section 13.8), and
//! the development certificate of `muructl run --https` (section 13.1):
//! the entry `localhost` of the certificate store in the user state
//! directory, which carries the run's application's names and its
//! `--host` names beside those of every other run and of a user daemon.

use std::path::PathBuf;

use anyhow::Context;
use muru_controller::certs;

/// The user cache directory for Muru (section 13.8): MURU_CACHE_DIR, else
/// the platform's cache location. A relative MURU_CACHE_DIR was made
/// absolute as muructl started (issue 1026), and a relative HOME or
/// XDG_CACHE_HOME is made absolute here, which the runtime library
/// unpacked under it needs: it goes on the PYTHONPATH of a host that may
/// start elsewhere (`--chdir`).
pub fn cache_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = env_path("MURU_CACHE_DIR") {
        return Ok(dir);
    }

    // Issue 1164: a relative HOME or XDG_CACHE_HOME is taken from the
    // directory the command runs in, so the directory is absolute.

    let absolute = |path: PathBuf| std::path::absolute(&path).unwrap_or(path);

    let home = env_path("HOME")
        .map(absolute)
        .context("HOME is not set, so the cache directory is unknown; set MURU_CACHE_DIR")?;

    if cfg!(target_os = "macos") {
        return Ok(home.join("Library").join("Caches").join("muru"));
    }

    Ok(env_path("XDG_CACHE_HOME")
        .map(absolute)
        .unwrap_or_else(|| home.join(".cache"))
        .join("muru"))
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The development certificate for the application `app` and the
/// `--host` names `hosts`: the store's, reissued only when it lacks one
/// of the names.
pub fn obtain(app: &str, hosts: &[String]) -> anyhow::Result<certs::Managed> {
    let mut asked: Vec<String> = hosts.to_vec();
    asked.extend(certs::app_names(app));

    certs::Store::in_state(&muru_controller::locations::user_state())
        .managed(&asked)
        .context("the development certificate")
}
