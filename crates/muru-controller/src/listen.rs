//! The files of Unix socket listeners (design specification sections 4.2
//! and 13.8, ADR 0142): the daemon, or a `muructl serve` process, binds
//! a listener's socket, gives the file its owner, group and mode, and
//! hands the listening socket to the edge, which never needs to write to
//! the directory. A file already at the path is removed only when it is
//! a socket nothing answers on.

use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

pub use muru_config::listen::{Address, LISTENERS_DIR, TUNNELS_DIR};

/// The file of one Unix socket listener, as its configuration has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketFile {
    /// The socket's absolute path.
    pub path: PathBuf,
    /// The user that owns it, as a name or a number; the service user,
    /// or whoever runs the process, when none.
    pub owner: Option<String>,
    /// Its group, as a name or a number; the owner's when none.
    pub group: Option<String>,
    /// Its permission bits.
    pub mode: u32,
    /// With no group stated, the file keeps the group its directory gave
    /// it rather than taking the owner's: what `muructl serve` wants,
    /// whose socket is in a volume a sidecar shares by the volume's
    /// group (section 13.9).
    pub group_of_directory: bool,
}

impl SocketFile {
    /// The file of a listener at `path` with nothing stated: the default
    /// owner, its group and mode 0660.
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            owner: None,
            group: None,
            mode: muru_config::listen::DEFAULT_MODE,
            group_of_directory: false,
        }
    }
}

/// What is at a socket's path before it is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// Nothing.
    Absent,
    /// A socket that refuses a connection: what a process that was
    /// killed left, which is removed.
    Stale,
    /// A socket something answers on.
    InUse,
    /// Something that is not a socket, which is never removed.
    NotSocket,
}

/// Look at what is at `path`, by connecting to it when it is a socket.
pub fn probe(path: &Path) -> std::io::Result<Found> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Found::Absent),
        Err(error) => return Err(error),
    };

    if !metadata.file_type().is_socket() {
        return Ok(Found::NotSocket);
    }

    match UnixStream::connect(path) {
        Ok(_) => Ok(Found::InUse),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => Ok(Found::Stale),

        // Removed between the two looks.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Found::Absent),
        Err(error) => Err(error),
    }
}

/// Bind the listener's socket and give its file the owner, group and
/// mode it is to have, before it listens, so nothing connects to it
/// under the permissions the bind left. `service` is the service user of
/// a daemon that is root (ADR 0026), which the edge runs as. The error
/// is what could not be done, for the caller to put `cannot listen on
/// unix:PATH` in front of.
pub fn bind(
    file: &SocketFile,
    service: Option<crate::host::Identity>,
) -> Result<UnixListener, String> {
    let path = &file.path;
    muru_config::listen::check_path_length(path)?;

    // The directory of an absolute path is the operator's.

    if let Some(parent) = path.parent()
        && !parent.is_dir()
    {
        return Err(format!(
            "the directory {} does not exist, and Muru does not create the directory of a \
             socket given by its path",
            parent.display()
        ));
    }

    match probe(path) {
        Ok(Found::Absent) => {}
        Ok(Found::Stale) => {
            std::fs::remove_file(path).map_err(|error| {
                format!("the socket nothing answers on could not be removed: {error}")
            })?;
        }
        Ok(Found::InUse) => return Err(in_use(path)),
        Ok(Found::NotSocket) => {
            return Err(format!(
                "{} exists and is not a socket, so it is not removed; move it away or name \
                 another path",
                path.display()
            ));
        }
        Err(error) => {
            return Err(format!(
                "what is at {} could not be looked at: {error}",
                path.display()
            ));
        }
    }

    let ids = ownership(file, service)?;
    let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
        .map_err(|error| error.to_string())?;
    let address = socket2::SockAddr::unix(path).map_err(|error| error.to_string())?;

    socket.bind(&address).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            in_use(path)
        } else {
            error.to_string()
        }
    })?;

    // From here the file is this process's own, and is removed if the
    // rest fails.

    let finished = permit(file, ids).and_then(|()| {
        socket
            .listen(BACKLOG)
            .map_err(|error| format!("the socket could not listen: {error}"))
    });

    if let Err(error) = finished {
        let _ = std::fs::remove_file(path);
        return Err(error);
    }

    Ok(UnixListener::from(std::os::fd::OwnedFd::from(socket)))
}

/// Give the file of a socket that is already bound the owner, group
/// and mode its configuration has now: what a reload does with a
/// listener it keeps, whose socket is the edge's own.
pub fn apply(file: &SocketFile, service: Option<crate::host::Identity>) -> Result<(), String> {
    permit(file, ownership(file, service)?)
}

/// Set the file's owner, group and mode.
fn permit(file: &SocketFile, (uid, gid): (Option<u32>, Option<u32>)) -> Result<(), String> {
    let path = &file.path;

    if uid.is_some() || gid.is_some() {
        std::os::unix::fs::chown(path, uid, gid).map_err(|error| {
            format!(
                "the socket could not be given its owner and group{}: {error}",
                match &file.group {
                    Some(group) if !crate::locations::caller_is_root() => format!(
                        " (a process that is not root can set a group its user belongs to, \
                         which {group} may not be)"
                    ),
                    _ => String::new(),
                }
            )
        })?;
    }

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(file.mode))
        .map_err(|error| format!("the socket's mode could not be set: {error}"))
}

/// Take note of a failed accept on one of the listeners beside the edge's
/// (the admin port, the metrics and webhook endpoints, a control socket),
/// as the edge does on its own (section 4.18, issue 1356): a failure of
/// the one connection or a shortage of descriptors or memory is logged,
/// no more often than every ten seconds, and the loop goes on after a
/// pause for a shortage. `what` names the listener in the log. The error
/// comes back when it is the listening socket's own, which ends the loop.
pub async fn accept_failed(
    what: &str,
    error: std::io::Error,
    failures: &mut muru_common::accept::Failures,
) -> std::io::Result<()> {
    let Some(retry) = failures.failed(&error) else {
        return Err(error);
    };

    if let Some(report) = retry.report {
        tracing::warn!("a connection to {what} could not be accepted: {report}");
    }

    if let Some(pause) = retry.pause {
        tokio::time::sleep(pause).await;
    }

    Ok(())
}

/// The connections of a listener as a stream that outlives a failed
/// accept, for the servers that take one (issue 1356): a failure of the
/// one connection or a shortage is dealt with as [`accept_failed`] does
/// and never reaches the server, which would end at it. A failure of the
/// listening socket itself is passed on.
pub fn surviving<S, T>(
    incoming: S,
    what: &'static str,
) -> impl futures::Stream<Item = std::io::Result<T>>
where
    S: futures::Stream<Item = std::io::Result<T>>,
{
    use futures::StreamExt as _;

    let state = (Box::pin(incoming), muru_common::accept::Failures::new());

    futures::stream::unfold(state, move |(mut incoming, mut failures)| async move {
        loop {
            match incoming.next().await? {
                Ok(connection) => return Some((Ok(connection), (incoming, failures))),
                Err(error) => {
                    if let Err(error) = accept_failed(what, error, &mut failures).await {
                        return Some((Err(error), (incoming, failures)));
                    }
                }
            }
        }
    })
}

/// The backlog of a listener's socket, as the standard library gives a
/// TCP listener.
const BACKLOG: i32 = 128;

/// What to say of a socket something answers on: the instance of Muru's
/// that holds it when one does, as a port in use names its holder (issue
/// 808).
fn in_use(path: &Path) -> String {
    let name = Address::Unix(path.to_path_buf()).to_string();

    match crate::registry::socket_holder(&crate::registry::readable_registries(), &name) {
        Some(holder) => format!(
            "the socket {} is in use by {}; choose another listener, or {}",
            path.display(),
            holder.describe(),
            holder.stop_hint()
        ),
        None => format!(
            "the socket {} is in use: something answers on it; choose another listener, or \
             stop what serves it",
            path.display()
        ),
    }
}

/// The user and group to give the file, each none to leave it as the
/// bind made it.
fn ownership(
    file: &SocketFile,
    service: Option<crate::host::Identity>,
) -> Result<(Option<u32>, Option<u32>), String> {
    let root = crate::locations::caller_is_root();
    let own_uid = crate::host::Identity::current_uid();
    let own_gid = crate::host::Identity::current_gid();

    // The owner: the one stated, else the service user under a root
    // daemon, else whoever runs the process, who owns what it binds.

    let stated = match &file.owner {
        Some(owner) => Some(
            crate::host::user_ids(owner)
                .map_err(|error| format!("owner = {owner:?}: {error:#}"))?,
        ),
        None => None,
    };

    if let Some((uid, _)) = stated
        && !root
        && uid != own_uid
    {
        return Err(format!(
            "owner = {:?}: a process that is not root cannot give the socket to another user; \
             it can set a group its own user belongs to, and a mode",
            file.owner.as_deref().unwrap_or_default()
        ));
    }

    let uid = match (stated, service) {
        (Some((uid, _)), _) => Some(uid),
        (None, Some(service)) if root => Some(service.uid),
        _ => None,
    };

    // The group: the one stated, else the stated owner's own, else the
    // service user's, else the process's own, whatever group the
    // directory would have given the file.

    let gid = match (&file.group, stated, service) {
        (Some(group), _, _) => Some(
            crate::host::group_id(group)
                .map_err(|error| format!("group = {group:?}: {error:#}"))?,
        ),
        (None, _, _) if file.group_of_directory => directory_group(&file.path),
        (None, Some((_, Some(primary))), _) => Some(primary),
        (None, _, Some(service)) if root => Some(service.gid),
        (None, _, _) => Some(own_gid),
    };

    Ok((uid, gid))
}

/// The group of the directory a socket is in, which a volume shared with
/// a sidecar carries.
fn directory_group(path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;

    std::fs::metadata(path.parent()?)
        .ok()
        .map(|metadata| metadata.gid())
}

/// Make the two directories of a daemon's runtime location that hold
/// listeners' sockets (section 13.8): `l`, for the sockets its file
/// names with a bare name, which every user passes through, since a
/// front proxy's user must reach a socket its group lets it connect to;
/// and `t`, for the sockets Muru makes for tunnels, which the service
/// user and its group alone pass through. Both belong to the service
/// user under a root daemon. Neither changes who reaches the rest of the
/// runtime location.
pub fn prepare_directories(
    run: &Path,
    service: Option<crate::host::Identity>,
) -> std::io::Result<()> {
    for (name, mode) in [(LISTENERS_DIR, 0o755), (TUNNELS_DIR, 0o750)] {
        let directory = run.join(name);
        std::fs::create_dir_all(&directory)?;

        if let Some(service) = service.filter(|_| crate::locations::caller_is_root()) {
            service.own(&directory)?;
        }

        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode))?;
    }

    Ok(())
}

/// Remove the sockets in `directory` that are not in `keep`: what a
/// daemon that starts does with the sockets in `l` and `t` its
/// configuration no longer names. Only sockets go; anything else there
/// is left. Returns what was removed.
pub fn sweep(directory: &Path, keep: &[PathBuf]) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    let mut removed = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let socket = entry
            .file_type()
            .is_ok_and(|file_type| file_type.is_socket());

        if socket && !keep.contains(&path) && std::fs::remove_file(&path).is_ok() {
            removed.push(path);
        }
    }

    removed.sort();
    removed
}

/// Remove a listener's socket file, when what is at its path is a
/// socket: at a full shutdown, and when a reload removes the listener.
pub fn remove(path: &Path) {
    let socket =
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket());

    if socket {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt as _;

    use super::*;

    fn mode_of(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn a_socket_nothing_answers_on_is_stale_and_one_that_answers_is_in_use() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("http.sock");

        assert_eq!(probe(&path).unwrap(), Found::Absent);

        // A listener that was dropped leaves its file, which refuses a
        // connection: what a daemon that was killed leaves.

        let listener = UnixListener::bind(&path).unwrap();
        assert_eq!(probe(&path).unwrap(), Found::InUse);
        drop(listener);
        assert!(path.exists());
        assert_eq!(probe(&path).unwrap(), Found::Stale);

        let file = directory.path().join("notes");
        std::fs::write(&file, "kept").unwrap();
        assert_eq!(probe(&file).unwrap(), Found::NotSocket);
        assert_eq!(probe(directory.path()).unwrap(), Found::NotSocket);
    }

    #[test]
    fn a_stale_socket_is_replaced_and_anything_else_is_left() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("http.sock");
        drop(UnixListener::bind(&path).unwrap());

        // The stale file is removed and the socket bound, with its mode.

        let listener = bind(&SocketFile::at(path.clone()), None).unwrap();
        assert_eq!(mode_of(&path), 0o660);
        assert!(UnixStream::connect(&path).is_ok());

        // A socket in use is refused as a port in use is, and stays.

        let error = bind(&SocketFile::at(path.clone()), None).unwrap_err();
        assert!(error.contains("is in use"), "{error}");
        assert!(UnixStream::connect(&path).is_ok());
        drop(listener);

        // A file that is not a socket is never removed.

        let file = directory.path().join("notes");
        std::fs::write(&file, "kept").unwrap();
        let error = bind(&SocketFile::at(file.clone()), None).unwrap_err();
        assert!(error.contains("is not a socket"), "{error}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");

        // The directory of a path is the operator's to make.

        let missing = directory.path().join("absent").join("http.sock");
        let error = bind(&SocketFile::at(missing), None).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn the_socket_has_the_mode_and_group_asked_for() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("http.sock");

        let own_gid = crate::host::Identity::current_gid();
        let file = SocketFile {
            mode: 0o600,
            group: Some(own_gid.to_string()),
            ..SocketFile::at(path.clone())
        };
        let _listener = bind(&file, None).unwrap();

        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        assert_eq!(metadata.gid(), own_gid);

        // With nothing stated the group is the process's own, whatever
        // the directory's is, unless the directory's is asked for.

        let other = directory.path().join("other.sock");
        let _listener = bind(&SocketFile::at(other.clone()), None).unwrap();
        assert_eq!(std::fs::symlink_metadata(&other).unwrap().gid(), own_gid);

        let shared = directory.path().join("shared.sock");
        let file = SocketFile {
            group_of_directory: true,
            ..SocketFile::at(shared.clone())
        };
        let _listener = bind(&file, None).unwrap();
        assert_eq!(
            std::fs::symlink_metadata(&shared).unwrap().gid(),
            std::fs::metadata(directory.path()).unwrap().gid()
        );

        // A group that does not exist is said, and no file is left.

        let unknown = directory.path().join("unknown.sock");
        let file = SocketFile {
            group: Some("no-such-group-of-murus".to_owned()),
            ..SocketFile::at(unknown.clone())
        };
        let error = bind(&file, None).unwrap_err();
        assert!(
            error.contains("group = \"no-such-group-of-murus\""),
            "{error}"
        );
        assert!(!unknown.exists());
    }

    #[test]
    fn a_process_that_is_not_root_cannot_name_another_owner() {
        if crate::locations::caller_is_root() {
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("http.sock");
        let file = SocketFile {
            owner: Some("0".to_owned()),
            ..SocketFile::at(path.clone())
        };

        let error = bind(&file, None).unwrap_err();
        assert!(
            error.contains("cannot give the socket to another user"),
            "{error}"
        );
        assert!(!path.exists());
    }

    #[test]
    fn a_path_too_long_to_bind_is_refused_with_the_limit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("s".repeat(muru_config::listen::PATH_LIMIT));

        let error = bind(&SocketFile::at(path), None).unwrap_err();
        assert!(error.contains("bytes long, past the"), "{error}");
    }

    #[test]
    fn the_directories_are_made_and_sockets_no_longer_named_are_removed() {
        let run = tempfile::tempdir().unwrap();
        prepare_directories(run.path(), None).unwrap();

        let listeners = run.path().join(LISTENERS_DIR);
        let tunnels = run.path().join(TUNNELS_DIR);
        assert_eq!(mode_of(&listeners), 0o755);
        assert_eq!(mode_of(&tunnels), 0o750);

        let kept = listeners.join("http.sock");
        let gone = listeners.join("old.sock");
        let notes = listeners.join("notes");
        let _kept = UnixListener::bind(&kept).unwrap();
        drop(UnixListener::bind(&gone).unwrap());
        std::fs::write(&notes, "kept").unwrap();

        assert_eq!(
            sweep(&listeners, std::slice::from_ref(&kept)),
            std::slice::from_ref(&gone)
        );
        assert!(kept.exists() && notes.exists() && !gone.exists());
        assert!(sweep(&tunnels, &[]).is_empty());

        // Removing a listener's file leaves anything that is no socket.

        remove(&notes);
        remove(&kept);
        assert!(notes.exists() && !kept.exists());
    }
}
