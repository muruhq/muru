//! The daemon's source store (design specification section 8.8, ADR
//! 0119, issue 865): source archives uploaded through the admin API and
//! unpacked into `STATE/sources/APP/DIGEST`, which a release then runs
//! from.
//!
//! An archive is what `muructl source pack` writes, a plain tar whose
//! SHA-256 names the source. Its bytes are spooled to a file as they
//! arrive, counted against the limit and digested; only an archive of
//! the digest it was announced with is unpacked, into a directory beside
//! where it will live, and moved into place once it is whole. Whatever
//! is refused on the way leaves nothing behind.
//!
//! A stored tree is read-only: directories `555`, files `444` or `555`,
//! owned by the daemon's user and readable by every user, as a release's
//! environment is. Beside each tree is its record, `DIGEST.json`, whose
//! modification time is when the source was last asked for, which is
//! what the removal of a source no release uses is counted from.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// The largest archive taken, and the most one may unpack to, when the
/// daemon's file does not say: 1 GiB.
pub const DEFAULT_MAX_SIZE: u64 = 1 << 30;

/// How long a source no release names is kept, so that the deploy that
/// follows an upload finds it.
pub const UNUSED_AFTER: Duration = Duration::from_secs(60 * 60);

/// The directory of the state directory the sources are kept in.
pub const DIRECTORY: &str = "sources";

/// What a digest starts with.
const PREFIX: &str = "sha256:";

/// What the name of a directory an upload is unpacked in starts with.
const INCOMING: &str = ".incoming-";

/// The modes of a stored directory, a stored file and a stored file its
/// owner could execute.
const MODES: (u32, u32, u32) = (0o555, 0o444, 0o555);

/// Numbers the uploads of this process, for the names of their
/// directories.
static SERIAL: AtomicU64 = AtomicU64::new(0);

/// Why an upload is refused or a source is not found.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Refusal {
    /// What was sent is not acceptable: the caller's mistake.
    #[error("{0}")]
    Invalid(String),
    /// The archive is larger than the limit, or unpacks to more.
    #[error("{0}")]
    TooLarge(String),
    /// The daemon could not write what it was given.
    #[error("{0}")]
    Failed(String),
}

impl Refusal {
    fn failed(what: &str, path: &Path, error: &std::io::Error) -> Self {
        Self::Failed(format!("{what} {}: {error}", path.display()))
    }
}

/// What the store records of a source, beside its tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The digest, as `sha256:` and 64 hexadecimal digits.
    pub digest: String,
    /// The size of the archive it was unpacked from.
    pub archive_bytes: u64,
    /// How many files and links it holds.
    pub files: u64,
    /// What its files hold together, in bytes.
    pub bytes: u64,
    /// When it was stored, Unix milliseconds.
    pub stored_unix_ms: u64,
    /// Where it was packed, as its first upload said.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub packed_from: String,
}

/// A source the store holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The application it is for.
    pub app: String,
    /// Its record.
    pub record: Record,
    /// The directory it was unpacked into.
    pub path: PathBuf,
    /// When it was last asked for: stored, or uploaded again.
    pub asked: SystemTime,
}

/// The hexadecimal digits of a digest written as `sha256:` and 64 of
/// them, in lower case.
pub fn digest_hex(digest: &str) -> Result<&str, String> {
    let hex = digest.strip_prefix(PREFIX).unwrap_or_default();

    if hex.len() == 64
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(hex)
    } else {
        Err(format!(
            "{digest:?} is not a source's digest: sha256: and 64 hexadecimal digits in lower case"
        ))
    }
}

/// Whether a symbolic link at `relative`, holding `target`, stays inside
/// the tree it is in: a relative target that does not climb out.
/// Lexical, so a link is judged by what it holds, the same when a source
/// is packed and when it is unpacked.
pub fn link_stays_inside(relative: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }

    let mut depth = relative.components().count().saturating_sub(1);

    for component in target.components() {
        match component {
            Component::ParentDir if depth == 0 => return false,
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }

    true
}

/// The store, by the directory it keeps everything in.
#[derive(Debug, Clone)]
pub struct Sources {
    root: PathBuf,
}

impl Sources {
    /// The store of the daemon whose state directory is `state`.
    pub fn new(state: &Path) -> Self {
        Self {
            root: state.join(DIRECTORY),
        }
    }

    /// Where the store keeps everything.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where an application's source of a digest is, held or not.
    pub fn tree(&self, app: &str, digest: &str) -> Result<PathBuf, String> {
        Ok(self.root.join(app).join(digest_hex(digest)?))
    }

    fn record_path(&self, app: &str, hex: &str) -> PathBuf {
        self.root.join(app).join(format!("{hex}.json"))
    }

    /// The source of a digest the store holds for an application, or
    /// none: a tree with its record.
    pub fn held(&self, app: &str, digest: &str) -> Option<Stored> {
        let hex = digest_hex(digest).ok()?;
        let path = self.root.join(app).join(hex);
        let record_path = self.record_path(app, hex);

        if !path.is_dir() {
            return None;
        }

        let text = std::fs::read_to_string(&record_path).ok()?;
        let record: Record = serde_json::from_str(&text).ok()?;
        let asked = std::fs::metadata(&record_path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);

        Some(Stored {
            app: app.to_owned(),
            record,
            path,
            asked,
        })
    }

    /// The source of a digest, as a deploy that names it needs it: the
    /// refusal says what to do when the store does not hold it.
    pub fn named(&self, app: &str, digest: &str) -> Result<Stored, String> {
        digest_hex(digest)?;

        self.held(app, digest).ok_or_else(|| {
            format!(
                "the daemon holds no source {digest} for {app}: a source is stored by the upload \
                 that comes before the deploy, and one no release uses is removed after an hour"
            )
        })
    }

    /// Note that a held source was asked for now, so that it is not
    /// removed as unused before the deploy that follows.
    pub fn touch(&self, stored: &Stored) {
        let Ok(hex) = digest_hex(&stored.record.digest) else {
            return;
        };

        if let Ok(file) = std::fs::File::options()
            .write(true)
            .open(self.record_path(&stored.app, hex))
        {
            let _ = file.set_modified(SystemTime::now());
        }
    }

    /// The applications the store holds something for, sorted.
    pub fn apps(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };

        let mut apps: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        apps.sort();
        apps
    }

    /// The sources held for an application, by digest.
    pub fn of(&self, app: &str) -> Vec<Stored> {
        let Ok(entries) = std::fs::read_dir(self.root.join(app)) else {
            return Vec::new();
        };

        let mut held: Vec<Stored> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                self.held(app, &format!("{PREFIX}{name}"))
            })
            .collect();
        held.sort_by(|a, b| a.record.digest.cmp(&b.record.digest));
        held
    }

    /// Begin an upload of the archive of `digest` for `app`, which is
    /// `size` bytes, of which no more than `limit` are taken.
    pub fn begin(
        &self,
        app: &str,
        digest: &str,
        size: u64,
        limit: u64,
    ) -> Result<Incoming, Refusal> {
        let hex = digest_hex(digest).map_err(Refusal::Invalid)?.to_owned();

        if size > limit {
            return Err(too_large(size, limit));
        }

        let parent = self.root.join(app);
        std::fs::create_dir_all(&parent)
            .and_then(|()| std::fs::set_permissions(&self.root, perms(0o755)))
            .and_then(|()| std::fs::set_permissions(&parent, perms(0o755)))
            .map_err(|error| Refusal::failed("creating", &parent, &error))?;

        let dir = parent.join(format!(
            "{INCOMING}{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = remove_tree(&dir);
        std::fs::create_dir(&dir).map_err(|error| Refusal::failed("creating", &dir, &error))?;

        let working = Working { dir };
        let archive = working.dir.join("archive.tar");
        let file = std::fs::File::create(&archive)
            .map_err(|error| Refusal::failed("writing", &archive, &error))?;

        Ok(Incoming {
            store: self.clone(),
            app: app.to_owned(),
            hex,
            size,
            limit,
            working,
            file: std::io::BufWriter::new(file),
            context: ring::digest::Context::new(&ring::digest::SHA256),
            written: 0,
        })
    }

    /// Remove an application's source of a digest, its tree and its
    /// record, and the application's directory when that leaves it
    /// empty. Gives what the tree took on disk; nothing when it was not
    /// held.
    pub fn remove(&self, app: &str, digest: &str) -> Result<u64, String> {
        let hex = digest_hex(digest)?;
        let tree = self.root.join(app).join(hex);
        let bytes = crate::disk::measure(&tree).map_or(0, |disk| disk.freed);

        remove_tree(&tree).map_err(|error| format!("removing {}: {error}", tree.display()))?;

        let record = self.record_path(app, hex);

        match std::fs::remove_file(&record) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("removing {}: {error}", record.display())),
        }

        let _ = std::fs::remove_dir(self.root.join(app));
        Ok(bytes)
    }

    /// Remove everything held for an application, as the removal of the
    /// application does.
    pub fn remove_app(&self, app: &str) -> Result<(), String> {
        let dir = self.root.join(app);

        remove_tree(&dir).map_err(|error| format!("removing {}: {error}", dir.display()))
    }

    /// Remove what uploads that never finished left: the directories
    /// they were unpacked in, and records and trees that lack the other.
    /// For the daemon's start, when no upload can be under way.
    pub fn clear_incoming(&self) {
        for app in self.apps() {
            let dir = self.root.join(&app);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };

            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();

                let whole = match name.strip_suffix(".json") {
                    Some(hex) => dir.join(hex).is_dir(),
                    None => {
                        !name.starts_with(INCOMING) && dir.join(format!("{name}.json")).exists()
                    }
                };

                if !whole {
                    let _ = remove_tree(&path);
                }
            }

            let _ = std::fs::remove_dir(&dir);
        }
    }
}

/// The directory an upload works in, removed with whatever is left in it
/// when the upload ends, however it ends.
#[derive(Debug)]
struct Working {
    dir: PathBuf,
}

impl Drop for Working {
    fn drop(&mut self) {
        let _ = remove_tree(&self.dir);
    }
}

/// An upload under way.
pub struct Incoming {
    store: Sources,
    app: String,
    hex: String,
    size: u64,
    limit: u64,
    working: Working,
    file: std::io::BufWriter<std::fs::File>,
    context: ring::digest::Context,
    written: u64,
}

impl Incoming {
    /// Take the next bytes of the archive.
    pub fn write(&mut self, chunk: &[u8]) -> Result<(), Refusal> {
        self.written += chunk.len() as u64;

        if self.written > self.limit {
            return Err(too_large(self.written, self.limit));
        }

        if self.written > self.size {
            return Err(Refusal::Invalid(format!(
                "the archive is longer than the {} bytes it was announced with",
                self.size
            )));
        }

        self.context.update(chunk);
        self.file
            .write_all(chunk)
            .map_err(|error| Refusal::failed("writing in", &self.working.dir, &error))
    }

    /// End the upload: check the archive is the one announced, unpack it
    /// and move the tree into place. Gives the source and whether this
    /// upload stored it; another that stored the same digest meanwhile
    /// is the one kept.
    pub fn finish(mut self, packed_from: &str) -> Result<(Stored, bool), Refusal> {
        let dir = self.working.dir.clone();
        self.file
            .flush()
            .map_err(|error| Refusal::failed("writing in", &dir, &error))?;

        if self.written != self.size {
            return Err(Refusal::Invalid(format!(
                "the archive is {} bytes, not the {} it was announced with",
                self.written, self.size
            )));
        }

        let found: String = self
            .context
            .finish()
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();

        if found != self.hex {
            return Err(Refusal::Invalid(format!(
                "the archive's digest is {PREFIX}{found}, not the {PREFIX}{} it was announced with",
                self.hex
            )));
        }

        // Unpacked beside where it will live, so the move into place is
        // a rename in one directory.

        let unpacked = dir.join("tree");
        let (files, bytes) = unpack(&dir.join("archive.tar"), &unpacked, self.limit)?;
        let digest = format!("{PREFIX}{}", self.hex);

        let record = Record {
            digest: digest.clone(),
            archive_bytes: self.size,
            files,
            bytes,
            stored_unix_ms: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
            packed_from: packed_from.to_owned(),
        };

        // The record is written first and the tree moved last, so a
        // tree in place always has its record.

        if let Some(held) = self.store.held(&self.app, &digest) {
            self.store.touch(&held);
            return Ok((held, false));
        }

        let record_path = self.store.record_path(&self.app, &self.hex);
        let text = serde_json::to_string_pretty(&record)
            .map_err(|error| Refusal::Failed(error.to_string()))?;
        std::fs::write(&record_path, text)
            .and_then(|()| std::fs::set_permissions(&record_path, perms(0o644)))
            .map_err(|error| Refusal::failed("writing", &record_path, &error))?;

        let tree = self.store.root.join(&self.app).join(&self.hex);

        if let Err(error) = std::fs::rename(&unpacked, &tree) {
            // Another upload of the same digest got there first.

            if let Some(held) = self.store.held(&self.app, &digest) {
                return Ok((held, false));
            }

            let _ = std::fs::remove_file(&record_path);
            return Err(Refusal::failed("moving the source to", &tree, &error));
        }

        std::fs::set_permissions(&tree, perms(MODES.0))
            .map_err(|error| Refusal::failed("closing", &tree, &error))?;

        let stored = self.store.held(&self.app, &digest).ok_or_else(|| {
            Refusal::Failed(format!("{} was stored and cannot be read", tree.display()))
        })?;

        Ok((stored, true))
    }
}

fn perms(mode: u32) -> std::fs::Permissions {
    std::fs::Permissions::from_mode(mode)
}

fn too_large(size: u64, limit: u64) -> Refusal {
    Refusal::TooLarge(format!(
        "the source is {} and the largest the daemon takes is {}; the daemon's max_source_size \
         raises it",
        muru_config::format_size_approx(size),
        muru_config::format_size_approx(limit)
    ))
}

/// The path of an archive's entry as it will be under the tree, when it
/// is one that stays there: relative, with no `..` in it.
fn entry_path(path: &Path) -> Result<PathBuf, Refusal> {
    let refused = |why: &str| Refusal::Invalid(format!("{} {why}", path.display()));
    let mut clean = PathBuf::new();

    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(refused("has .. in its path, which would leave the source"));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(refused("is an absolute path"));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(refused("names nothing"));
    }

    Ok(clean)
}

/// Make the directories above `relative` under `tree`, refusing a path
/// that would pass through a link or a file the archive put there.
fn make_parents(tree: &Path, relative: &Path) -> Result<(), Refusal> {
    let mut path = tree.to_path_buf();
    let Some(parent) = relative.parent() else {
        return Ok(());
    };

    for part in parent.components() {
        path.push(part);

        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(Refusal::Invalid(format!(
                    "{} lies under {}, which is not a directory of the archive",
                    relative.display(),
                    path.strip_prefix(tree).unwrap_or(&path).display()
                )));
            }
            Err(_) => std::fs::create_dir(&path)
                .map_err(|error| Refusal::failed("creating", &path, &error))?,
        }
    }

    Ok(())
}

/// Unpack the archive into the new directory `tree`: files, directories
/// and links that stay inside, and nothing else, holding no more than
/// `limit` bytes together. Gives how many files and links there are and
/// what the files hold. The tree is left read-only but for its top,
/// which the caller closes once it is in place.
fn unpack(archive: &Path, tree: &Path, limit: u64) -> Result<(u64, u64), Refusal> {
    let unreadable = |error: std::io::Error| {
        Refusal::Invalid(format!("the archive cannot be read as a tar file: {error}"))
    };

    let file = std::fs::File::open(archive)
        .map_err(|error| Refusal::failed("reading", archive, &error))?;
    let mut reader = tar::Archive::new(std::io::BufReader::new(file));

    std::fs::create_dir(tree).map_err(|error| Refusal::failed("creating", tree, &error))?;

    let mut files = 0;
    let mut bytes = 0;

    for entry in reader.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let named = entry.path().map_err(unreadable)?.into_owned();
        let relative = entry_path(&named)?;
        let path = tree.join(&relative);
        let kind = entry.header().entry_type();

        if kind.is_dir() {
            make_parents(tree, &relative.join("x"))?;
            continue;
        }

        make_parents(tree, &relative)?;

        if kind.is_symlink() {
            let target = entry
                .link_name()
                .map_err(unreadable)?
                .ok_or_else(|| {
                    Refusal::Invalid(format!("{} is a link to nothing", named.display()))
                })?
                .into_owned();

            if !link_stays_inside(&relative, &target) {
                return Err(Refusal::Invalid(format!(
                    "{} is a symbolic link to {}, outside the source",
                    named.display(),
                    target.display()
                )));
            }

            std::os::unix::fs::symlink(&target, &path)
                .map_err(|error| Refusal::failed("writing", &path, &error))?;
            files += 1;
            continue;
        }

        if !kind.is_file() {
            return Err(Refusal::Invalid(format!(
                "{} is not a file, a directory or a symbolic link, and a source holds nothing \
                 else",
                named.display()
            )));
        }

        // The header's size is what the archive says the file holds, and
        // the bytes read are what it does.

        bytes += entry.header().size().map_err(unreadable)?;

        if bytes > limit {
            return Err(too_large(bytes, limit));
        }

        let mode = entry.header().mode().map_err(unreadable)?;

        let mut out = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::AlreadyExists => {
                    Refusal::Invalid(format!("{} is in the archive twice", named.display()))
                }
                _ => Refusal::failed("writing", &path, &error),
            })?;

        std::io::copy(&mut entry.by_ref().take(limit), &mut out)
            .map_err(|error| Refusal::failed("writing", &path, &error))?;

        let mode = if mode & 0o100 != 0 { MODES.2 } else { MODES.1 };

        out.set_permissions(perms(mode))
            .map_err(|error| Refusal::failed("closing", &path, &error))?;
        files += 1;
    }

    close_directories(tree, false)?;
    Ok((files, bytes))
}

/// Make every directory under `tree` read-only, and `tree` itself when
/// `top` is set.
fn close_directories(tree: &Path, top: bool) -> Result<(), Refusal> {
    let entries =
        std::fs::read_dir(tree).map_err(|error| Refusal::failed("reading", tree, &error))?;

    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            close_directories(&entry.path(), true)?;
        }
    }

    if top {
        std::fs::set_permissions(tree, perms(MODES.0))
            .map_err(|error| Refusal::failed("closing", tree, &error))?;
    }

    Ok(())
}

/// Remove a file or a directory with everything under it, read-only
/// directories among them. A path that does not exist is removed.
pub fn remove_tree(path: &Path) -> std::io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    if !metadata.is_dir() {
        return std::fs::remove_file(path);
    }

    // A directory must be writable for what it holds to be removed.

    std::fs::set_permissions(path, perms(0o755))?;

    for entry in std::fs::read_dir(path)? {
        remove_tree(&entry?.path())?;
    }

    std::fs::remove_dir(path)
}

/// Which of an application's stored sources go, given the digests its
/// releases name: `released` are those of releases just removed, which
/// go at once when no release names them still, and any other that no
/// release names goes once it was last asked for `UNUSED_AFTER` ago.
pub fn unused(
    held: &[Stored],
    named: &[String],
    released: &[String],
    now: SystemTime,
) -> Vec<Stored> {
    held.iter()
        .filter(|stored| !named.contains(&stored.record.digest))
        .filter(|stored| {
            released.contains(&stored.record.digest)
                || now
                    .duration_since(stored.asked)
                    .is_ok_and(|age| age >= UNUSED_AFTER)
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: u64 = 946_684_800;

    /// What a test puts in an archive.
    enum Item<'a> {
        File(&'a str, &'a [u8], u32),
        Link(&'a str, &'a str),
        Other(&'a str, tar::EntryType),
    }

    fn archive(items: &[Item<'_>]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        for item in items {
            let mut header = tar::Header::new_gnu();
            header.set_mtime(TIME);

            match item {
                Item::File(path, content, mode) => {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_mode(*mode);
                    header.set_size(content.len() as u64);
                    set_path(&mut header, path);
                    header.set_cksum();
                    builder.append(&header, *content).unwrap();
                }
                Item::Link(path, target) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_mode(0o777);
                    header.set_size(0);
                    set_path(&mut header, path);
                    header.set_link_name_literal(target).unwrap();
                    header.set_cksum();
                    builder.append(&header, std::io::empty()).unwrap();
                }
                Item::Other(path, kind) => {
                    header.set_entry_type(*kind);
                    header.set_mode(0o644);
                    header.set_size(0);
                    set_path(&mut header, path);
                    header.set_cksum();
                    builder.append(&header, std::io::empty()).unwrap();
                }
            }
        }

        builder.into_inner().unwrap()
    }

    /// Write a path into a header as it is given, which the tar crate's
    /// own setter refuses for the paths an unpacker must refuse.
    fn set_path(header: &mut tar::Header, path: &str) {
        let name = &mut header.as_old_mut().name;
        name.fill(0);
        name[..path.len()].copy_from_slice(path.as_bytes());
    }

    fn digest(bytes: &[u8]) -> String {
        let hex: String = ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("{PREFIX}{hex}")
    }

    fn store_as(
        sources: &Sources,
        bytes: &[u8],
        digest: &str,
        limit: u64,
    ) -> Result<(Stored, bool), Refusal> {
        let mut incoming = sources.begin("shop", digest, bytes.len() as u64, limit)?;

        for chunk in bytes.chunks(700) {
            incoming.write(chunk)?;
        }

        incoming.finish("/home/dev/shop")
    }

    fn store(sources: &Sources, bytes: &[u8]) -> Result<(Stored, bool), Refusal> {
        store_as(sources, bytes, &digest(bytes), DEFAULT_MAX_SIZE)
    }

    /// The names in the application's directory, which is gone when
    /// nothing is left.
    fn left(sources: &Sources) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(sources.root().join("shop"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn an_archive_is_unpacked_read_only_and_stored_once() {
        let state = tempfile::tempdir().unwrap();
        let sources = Sources::new(state.path());
        let bytes = archive(&[
            Item::File("app.py", b"application = None\n", 0o644),
            Item::File("bin/run", b"#!/bin/sh\n", 0o755),
            Item::Link("bin/again", "run"),
            Item::Link("pkg/up", "../app.py"),
        ]);

        let (stored, new) = store(&sources, &bytes).unwrap();
        assert!(new);
        assert_eq!(stored.record.files, 4);
        assert_eq!(stored.record.bytes, 29);
        assert_eq!(stored.record.archive_bytes, bytes.len() as u64);
        assert_eq!(stored.record.packed_from, "/home/dev/shop");
        assert_eq!(stored.path, sources.tree("shop", &digest(&bytes)).unwrap());

        assert_eq!(mode(&stored.path), 0o555);
        assert_eq!(mode(&stored.path.join("bin")), 0o555);
        assert_eq!(mode(&stored.path.join("app.py")), 0o444);
        assert_eq!(mode(&stored.path.join("bin/run")), 0o555);
        assert_eq!(
            std::fs::read(stored.path.join("pkg/up")).unwrap(),
            b"application = None\n"
        );

        // The same archive again stores nothing new, and nothing of the
        // upload is left beside the tree and its record.

        let (again, new) = store(&sources, &bytes).unwrap();
        assert!(!new);
        assert_eq!(again.record, stored.record);
        assert_eq!(left(&sources).len(), 2);

        assert_eq!(
            sources.of("shop"),
            vec![sources.held("shop", &digest(&bytes)).unwrap()]
        );
        assert_eq!(sources.apps(), ["shop"]);

        assert!(sources.remove("shop", &digest(&bytes)).unwrap() > 0);
        assert!(!sources.root().join("shop").exists());
    }

    #[test]
    fn what_is_refused_leaves_nothing_behind() {
        let state = tempfile::tempdir().unwrap();
        let sources = Sources::new(state.path());
        let good = Item::File("app.py", b"x = 1\n", 0o644);

        let cases: Vec<(Vec<u8>, &str)> = vec![
            (
                archive(&[
                    Item::File("ok.py", b"", 0o644),
                    Item::File("/etc/x", b"", 0o644),
                ]),
                "is an absolute path",
            ),
            (
                archive(&[Item::File("a/../../x", b"", 0o644)]),
                "has .. in its path",
            ),
            (
                archive(&[Item::Link("out", "../outside")]),
                "outside the source",
            ),
            (
                archive(&[Item::Link("out", "/etc/passwd")]),
                "outside the source",
            ),
            (
                archive(&[Item::Link("d", "e"), Item::File("d/x", b"", 0o644)]),
                "is not a directory of the archive",
            ),
            (
                archive(&[Item::Other("dev", tar::EntryType::Char)]),
                "is not a file, a directory or a symbolic link",
            ),
            (
                archive(&[Item::Other("pipe", tar::EntryType::Fifo)]),
                "is not a file, a directory or a symbolic link",
            ),
            (
                archive(&[Item::Other("hard", tar::EntryType::Link)]),
                "is not a file, a directory or a symbolic link",
            ),
            (
                archive(&[Item::File("x", b"1", 0o644), Item::File("x", b"2", 0o644)]),
                "is in the archive twice",
            ),
            (
                b"not a tar file at all, only some text".repeat(40),
                "cannot be read as a tar file",
            ),
        ];

        for (bytes, why) in cases {
            let error = store(&sources, &bytes).unwrap_err();
            assert!(matches!(error, Refusal::Invalid(_)), "{error:?}");
            assert!(error.to_string().contains(why), "{error} lacks {why:?}");
            assert_eq!(left(&sources), Vec::<String>::new(), "after {why}");
        }

        // The wrong digest, checked before anything is unpacked.

        let bytes = archive(&[good]);
        let other = digest(b"something else");
        let error = store_as(&sources, &bytes, &other, DEFAULT_MAX_SIZE).unwrap_err();
        assert!(
            error.to_string().contains("the archive's digest is"),
            "{error}"
        );
        assert_eq!(left(&sources), Vec::<String>::new());

        // Over the limit: as announced, as it arrives, and as unpacked.

        let error = store_as(&sources, &bytes, &digest(&bytes), 100).unwrap_err();
        assert!(matches!(error, Refusal::TooLarge(_)), "{error:?}");

        let mut incoming = sources.begin("shop", &digest(&bytes), 100, 100).unwrap();
        let error = incoming.write(&bytes).unwrap_err();
        assert!(matches!(error, Refusal::TooLarge(_)), "{error:?}");
        drop(incoming);

        let large = archive(&[Item::File("big", &[b'x'; 4096], 0o644)]);
        let limit = large.len() as u64;
        assert!(store_as(&sources, &large, &digest(&large), limit).is_ok());
        sources.remove("shop", &digest(&large)).unwrap();

        let two = archive(&[
            Item::File("a", &[b'x'; 4096], 0o644),
            Item::File("b", &[b'x'; 4096], 0o644),
        ]);
        let error = store_as(&sources, &two, &digest(&two), 8000).unwrap_err();
        assert!(matches!(error, Refusal::TooLarge(_)), "{error:?}");
        assert_eq!(left(&sources), Vec::<String>::new());

        // A digest that is not one.

        for bad in ["", "sha256:abc", "md5:0000", &digest(&bytes).to_uppercase()] {
            assert!(matches!(
                sources.begin("shop", bad, 1, 100),
                Err(Refusal::Invalid(_))
            ));
        }
    }

    #[test]
    fn a_source_goes_with_its_last_release_or_when_unused_for_an_hour() {
        let state = tempfile::tempdir().unwrap();
        let sources = Sources::new(state.path());
        let one = archive(&[Item::File("one.py", b"1\n", 0o644)]);
        let two = archive(&[Item::File("two.py", b"2\n", 0o644)]);
        let three = archive(&[Item::File("three.py", b"3\n", 0o644)]);

        for bytes in [&one, &two, &three] {
            store(&sources, bytes).unwrap();
        }

        let held = sources.of("shop");
        let now = SystemTime::now();
        let digests = |found: Vec<Stored>| -> Vec<String> {
            found
                .into_iter()
                .map(|stored| stored.record.digest)
                .collect()
        };

        // One is named by a release, two was a removed release's, three
        // was uploaded and never deployed.

        let named = vec![digest(&one)];
        let released = vec![digest(&two), digest(&one)];
        assert_eq!(
            digests(unused(&held, &named, &released, now)),
            [digest(&two)]
        );

        let later = now + UNUSED_AFTER;
        let mut gone = digests(unused(&held, &named, &[], later));
        gone.sort();
        let mut expected = vec![digest(&two), digest(&three)];
        expected.sort();
        assert_eq!(gone, expected);

        // Asked for again, an unused source has another hour.

        let old = now - UNUSED_AFTER * 2;
        let record = sources.record_path("shop", digest_hex(&digest(&three)).unwrap());
        std::fs::File::options()
            .write(true)
            .open(&record)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(
            digests(unused(&sources.of("shop"), &named, &[], now)),
            [digest(&three)]
        );

        sources.touch(&sources.held("shop", &digest(&three)).unwrap());
        assert!(unused(&sources.of("shop"), &named, &[], now).is_empty());

        // What an upload that never finished left goes at start.

        let dir = sources.root().join("shop");
        std::fs::create_dir(dir.join(".incoming-1-1")).unwrap();
        std::fs::write(dir.join(".incoming-1-1/archive.tar"), b"part").unwrap();
        std::fs::write(dir.join(format!("{}.json", "0".repeat(64))), b"{}").unwrap();
        sources.clear_incoming();
        assert_eq!(left(&sources).len(), 6);

        sources.remove_app("shop").unwrap();
        assert!(!dir.exists());
        assert!(sources.named("shop", &digest(&one)).is_err());
    }

    #[test]
    fn a_link_is_judged_by_what_it_holds() {
        let inside =
            |link: &str, target: &str| link_stays_inside(Path::new(link), Path::new(target));

        assert!(inside("a", "b"));
        assert!(inside("d/a", "../b"));
        assert!(inside("d/a", "./e/../../b"));
        assert!(!inside("a", "../b"));
        assert!(!inside("d/a", "../../b"));
        assert!(!inside("a", "/b"));
    }
}
