//! Static files (design specification section 4.9): a route that names a
//! directory is served by the edge, with ETag and Last-Modified,
//! conditional requests, single ranges, precompressed variants next to
//! the file, index files for directories, a redirect to the slash form of
//! a directory, cache headers, and a fallback file for single-page
//! applications. Hidden files are never served, paths are normalised and
//! checked against the name on disk, and every file is opened beneath its
//! directory's held descriptor (`muru_common::beneath`), so a symbolic link
//! is followed only where it stays inside and nothing is opened again by
//! path after the check.

use std::io::{Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use muru_common::beneath::{self, Failure, Root};

use bytes::Bytes;
use http::header::{
    ACCEPT_RANGES, ALLOW, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, LAST_MODIFIED, LOCATION, RANGE,
    SERVER, VARY,
};
use http::{HeaderMap, HeaderValue, Method, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::Frame;
use muru_proto::edge::v1 as pb;

use crate::ResponseBody;
use crate::compression::{Compression, Encoding};

/// How big each chunk of a file body is: a file no larger is read and
/// sent whole.
pub(crate) const CHUNK: usize = 256 * 1024;

/// A static route, as the snapshot describes it.
#[derive(Debug)]
pub struct StaticRoute {
    /// The directory served, held open once it has been opened.
    pub root: Root,
    /// The files tried, in order, when a directory is requested.
    pub index: Vec<String>,
    /// The file served for any path that has no file, for single-page
    /// applications.
    pub fallback_file: Option<String>,
    /// Cache headers.
    pub cache: Cache,
    /// Whether a directory asked for without a trailing slash is
    /// redirected to the slash form.
    pub redirect_slash: bool,
    /// Whether a path may differ from the file's name on disk in case
    /// and Unicode normalisation.
    pub case_insensitive: bool,
}

/// The cache headers a static route sends.
#[derive(Debug, Default)]
pub struct Cache {
    /// `max-age`, when set.
    pub max_age: Option<u64>,
    /// Whether `immutable` is added.
    pub immutable: bool,
    /// Files that get `no-cache` instead, by pattern on their path within
    /// the route.
    pub except: Option<globset::GlobSet>,
}

/// What a static route or a release's own directory is made from, as
/// the snapshot carries it (section 4.9).
pub struct Settings<'a> {
    /// The directory served.
    pub directory: &'a str,
    /// The files tried, in order, when a directory is requested.
    pub index: &'a [String],
    /// The file served for paths with no file of their own; none when empty.
    pub fallback_file: &'a str,
    /// `max-age`; none when 0.
    pub cache_max_age_s: u64,
    /// Whether `immutable` is added.
    pub cache_immutable: bool,
    /// Files that get `no-cache` instead, by pattern.
    pub cache_except: &'a [String],
    /// Do not redirect a directory to its slash form.
    pub no_redirect_slash: bool,
    /// Accept names that differ from the file's on disk.
    pub case_insensitive: bool,
    /// The user the directory must be owned by, for one Muru provides
    /// (issue 849), such as an application's media part.
    pub owner: Option<u32>,
}

impl StaticRoute {
    /// A route from a snapshot's route message, when it names a directory.
    pub fn from_message(route: &pb::Route) -> Result<Option<Self>, String> {
        if route.static_dir.is_empty() {
            return Ok(None);
        }

        Ok(Some(Self::new(&Settings {
            directory: &route.static_dir,
            index: &route.index,
            fallback_file: &route.fallback_file,
            cache_max_age_s: route.cache_max_age_s,
            cache_immutable: route.cache_immutable,
            cache_except: &route.cache_except,
            no_redirect_slash: route.no_redirect_slash,
            case_insensitive: route.case_insensitive,
            owner: None,
        })?))
    }

    /// A release's own directory, from its snapshot message.
    pub fn from_static_dir(entry: &pb::StaticDir) -> Result<Self, String> {
        Self::new(&Settings {
            directory: &entry.dir,
            index: &entry.index,
            fallback_file: &entry.fallback_file,
            cache_max_age_s: entry.cache_max_age_s,
            cache_immutable: entry.cache_immutable,
            cache_except: &entry.cache_except,
            no_redirect_slash: entry.no_redirect_slash,
            case_insensitive: entry.case_insensitive,
            owner: entry.owner,
        })
    }

    /// A route from its settings, the cache patterns compiled.
    pub fn new(settings: &Settings<'_>) -> Result<Self, String> {
        let mut builder = globset::GlobSetBuilder::new();

        for pattern in settings.cache_except {
            builder.add(
                globset::Glob::new(pattern)
                    .map_err(|error| format!("cache.except {pattern:?}: {error}"))?,
            );
        }

        let except = if settings.cache_except.is_empty() {
            None
        } else {
            Some(
                builder
                    .build()
                    .map_err(|error| format!("cache.except: {error}"))?,
            )
        };

        Ok(Self {
            root: match settings.owner {
                Some(owner) => Root::owned_by(settings.directory, owner),
                None => Root::new(settings.directory),
            },
            index: if settings.index.is_empty() {
                vec!["index.html".to_owned()]
            } else {
                settings.index.to_vec()
            },
            fallback_file: (!settings.fallback_file.is_empty())
                .then(|| settings.fallback_file.to_owned()),
            cache: Cache {
                max_age: (settings.cache_max_age_s > 0).then_some(settings.cache_max_age_s),
                immutable: settings.cache_immutable,
                except,
            },
            redirect_slash: !settings.no_redirect_slash,
            case_insensitive: settings.case_insensitive,
        })
    }
}

/// What serving produced.
pub enum Outcome {
    /// A response, with what the access log records about it.
    Served {
        /// The response.
        response: Response<ResponseBody>,
        /// Its status.
        status: u16,
        /// The reason, for the access log.
        reason: &'static str,
        /// The body's length.
        bytes: u64,
    },
    /// No file answers; the route's fallback target takes the request,
    /// or it is refused.
    Fallback,
    /// The method is not one files answer to and nothing else takes it.
    MethodNotAllowed,
}

/// A file found for a request, open, with what `fstat` said of it.
pub(crate) struct Found {
    /// The open file.
    pub(crate) file: std::fs::File,
    /// Its name, for the content type.
    pub(crate) name: PathBuf,
    /// Its path within the route, for the cache patterns.
    pub(crate) relative: String,
    pub(crate) length: u64,
    pub(crate) modified: Option<SystemTime>,
    /// The precompressed variant the client takes, looked for with the
    /// file itself.
    pub(crate) variant: Option<Variant>,
}

/// A precompressed variant of a file, open.
pub(crate) struct Variant {
    pub(crate) file: std::fs::File,
    pub(crate) length: u64,
    pub(crate) encoding: Encoding,
}

impl Found {
    /// The file found, from the descriptor opened for it: none when it is
    /// not a regular file.
    pub(crate) fn from_opened(
        opened: beneath::Opened,
        name: PathBuf,
        relative: String,
    ) -> Option<Self> {
        if !opened.metadata.is_file() {
            return None;
        }

        Some(Self {
            length: opened.metadata.len(),
            modified: opened.metadata.modified().ok(),
            file: opened.file,
            name,
            relative,
            variant: None,
        })
    }
}

/// Where a request's path led.
enum Resolved {
    File(Found),
    RedirectToSlash,
    Nothing,
}

/// Serve a request against a static route. `within` is the request path
/// below the route's prefix, `target` the whole path with its query for
/// a redirect, and `policy` says which precompressed variants a client
/// may be given.
pub async fn serve(
    route: &Arc<StaticRoute>,
    method: &Method,
    within: &str,
    target: &str,
    headers: &HeaderMap,
    policy: &Compression,
) -> Outcome {
    if method != Method::GET && method != Method::HEAD {
        return Outcome::MethodNotAllowed;
    }

    let trailing_slash = within.ends_with('/') || within.is_empty();

    // The path, the fallback file when nothing answers it, and the
    // precompressed variants are looked for in one call on the blocking
    // pool, since each call there is a hand-off between threads. A hidden
    // or climbing path has no file; it falls through like any other path
    // without one.

    let components = request_components(within);

    let accepted = if policy.enabled {
        policy.accepted(headers.get(http::header::ACCEPT_ENCODING))
    } else {
        Vec::new()
    };
    let route_for_resolve = Arc::clone(route);

    let resolved = tokio::task::spawn_blocking(move || {
        let route = &route_for_resolve;
        let resolved = components.map_or(Resolved::Nothing, |components| {
            resolve(route, &components, trailing_slash)
        });

        let resolved = match (resolved, &route.fallback_file) {
            (Resolved::Nothing, Some(name)) => match request_components(name) {
                Some(components) => match resolve(route, &components, false) {
                    Resolved::File(found) => Resolved::File(found),
                    _ => Resolved::Nothing,
                },
                None => Resolved::Nothing,
            },
            (resolved, _) => resolved,
        };

        match resolved {
            Resolved::File(mut found) => {
                found.variant = precompressed(&route.root, Path::new(&found.relative), &accepted);
                Resolved::File(found)
            }
            other => other,
        }
    })
    .await
    .unwrap_or(Resolved::Nothing);

    let found = match resolved {
        Resolved::File(found) => found,
        Resolved::RedirectToSlash => {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));

            let location = if query.is_empty() {
                format!("{path}/")
            } else {
                format!("{path}/?{query}")
            };
            return redirect(&location);
        }
        Resolved::Nothing => return Outcome::Fallback,
    };

    respond(Some(route), method, headers, found).await
}

/// Why a hinted path is not served.
pub(crate) enum Located {
    /// The path is not absolute, lies outside every root, leaves its root
    /// by a symbolic link, or its root is one Muru provides that is not
    /// owned by its user.
    Refused,
    /// The path names nothing, or not a regular file, or the file or its
    /// root cannot be opened.
    Missing,
}

/// Where a hinted path leads: a regular file beneath one of the roots,
/// opened beneath the root's held descriptor (section 4.9). On the
/// blocking pool.
fn locate(candidate: &Path, roots: &[Arc<Root>]) -> Result<Found, Located> {
    let (root, rest) = beneath::locate(roots, candidate).map_err(|_| Located::Refused)?;

    let opened = match root.open(&rest) {
        Ok(opened) => opened,
        Err(Failure::Escapes) => return Err(Located::Refused),
        Err(Failure::NotOwned(text)) => {
            tracing::warn!(root = %root.path().display(), "{text}; a hinted file beneath it is refused");
            return Err(Located::Refused);
        }
        Err(Failure::Missing) => return Err(Located::Missing),
        Err(failure @ (Failure::Root(_) | Failure::Unreadable(_))) => {
            tracing::warn!(path = %candidate.display(), "a hinted file could not be opened: {failure}");
            return Err(Located::Missing);
        }
    };

    Found::from_opened(opened, candidate.to_path_buf(), String::new()).ok_or(Located::Missing)
}

/// Section 4.9: serve the file an application's X-Muru-Sendfile header
/// names, with the status and headers of the application's response
/// around it. A 200 gets the static behaviour of conditional and range
/// requests; any other status sends the whole file as it is. `strip`
/// names the hint headers, which never reach the client.
pub async fn serve_hint(
    path: &str,
    roots: &[Arc<Root>],
    method: &Method,
    headers: &HeaderMap,
    head: &muru_proto::worker::v1::ResponseHead,
    strip: &[&str],
) -> Result<Outcome, crate::errors::Problem> {
    let candidate = PathBuf::from(path);
    let roots = roots.to_vec();
    let located = tokio::task::spawn_blocking(move || locate(&candidate, &roots))
        .await
        .unwrap_or(Err(Located::Missing));

    serve_located(path, located, method, headers, head, strip).await
}

/// Serve a hinted file already looked for: by the edge beneath an
/// upstream's roots, or by a worker beneath its mount's, whose descriptor
/// came on the link (section 4.9). A refusal or a missing file is the
/// problem the client is answered with, logged with the path.
pub(crate) async fn serve_located(
    path: &str,
    located: Result<Found, Located>,
    method: &Method,
    headers: &HeaderMap,
    head: &muru_proto::worker::v1::ResponseHead,
    strip: &[&str],
) -> Result<Outcome, crate::errors::Problem> {
    let found = match located {
        Ok(found) => found,
        Err(Located::Refused) => {
            tracing::warn!(
                path,
                "the application named a file outside the mount's sendfile_roots; refused"
            );
            return Err(refused());
        }
        Err(Located::Missing) => {
            tracing::warn!(path, "the application named a file that is not there");
            return Err(missing());
        }
    };

    let status = u16::try_from(head.status).unwrap_or(500);
    let empty = HeaderMap::new();
    let conditional = if status == 200 { headers } else { &empty };
    let mut outcome = respond(None, method, conditional, found).await;

    if let Outcome::Served {
        response,
        status: served,
        ..
    } = &mut outcome
    {
        // The application's own headers go with the file, except those
        // the file itself decides, the hints and what the edge sets.

        let own = response.headers_mut();

        for header in &head.headers {
            let name = String::from_utf8_lossy(&header.name).to_ascii_lowercase();

            if strip.contains(&name.as_str())
                || name.starts_with("x-muru-")
                || matches!(
                    name.as_str(),
                    "content-length"
                        | "content-range"
                        | "accept-ranges"
                        | "etag"
                        | "last-modified"
                        | "transfer-encoding"
                        | "connection"
                        | "server"
                )
            {
                continue;
            }

            if let (Ok(name), Ok(value)) = (
                http::HeaderName::from_bytes(&header.name),
                HeaderValue::from_bytes(&header.value),
            ) {
                if name == CONTENT_TYPE {
                    own.insert(name, value);
                } else {
                    own.append(name, value);
                }
            }
        }

        if status != 200 {
            *response.status_mut() = crate::status_code(head.status);
            *served = status;
        }
    }

    Ok(outcome)
}

/// The answer to a hint naming a file it may not.
fn refused() -> crate::errors::Problem {
    crate::errors::Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "sendfile_refused",
        "The application named a file the edge may not send.",
    )
}

/// The answer to a hint naming a file that is not there, or that cannot
/// be read.
pub(crate) fn missing() -> crate::errors::Problem {
    crate::errors::Problem::new(
        StatusCode::NOT_FOUND,
        "sendfile_missing",
        "The file the application named is not there.",
    )
}

/// The path's components below the route, percent-decoded and
/// normalised, or none when it tries to climb out or names a hidden
/// file.
fn request_components(within: &str) -> Option<Vec<String>> {
    let decoded = percent_encoding::percent_decode_str(within)
        .decode_utf8()
        .ok()?;

    if decoded.contains('\0') {
        return None;
    }

    let mut components = Vec::new();

    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            hidden if hidden.starts_with('.') => return None,
            name => components.push(name.to_owned()),
        }
    }

    Some(components)
}

/// Find the file a request names, on the blocking pool: the path is
/// opened beneath the route's directory, matched against the name on
/// disk, and a directory yields its index file or a redirect.
fn resolve(route: &StaticRoute, components: &[String], trailing_slash: bool) -> Resolved {
    let rest: PathBuf = components.iter().collect();

    let opened = match route.root.open(&rest) {
        Ok(opened) => opened,
        Err(Failure::Missing) => return Resolved::Nothing,

        // A directory that is not there serves nothing, as an empty one
        // does, without a line for every request: an image's collected
        // files may simply be absent (issue 1104).
        Err(Failure::Root(_)) if !route.root.path().exists() => return Resolved::Nothing,
        Err(Failure::Escapes) => {
            tracing::warn!(
                path = %route.root.path().join(&rest).display(),
                "a static path leaves its directory and was refused"
            );
            return Resolved::Nothing;
        }
        Err(failure) => {
            tracing::warn!(
                path = %route.root.path().join(&rest).display(),
                "a static file could not be opened: {failure}"
            );
            return Resolved::Nothing;
        }
    };

    if !route.case_insensitive && !same_names(route.root.path(), components) {
        return Resolved::Nothing;
    }

    if opened.metadata.is_dir() {
        if !trailing_slash && route.redirect_slash {
            return Resolved::RedirectToSlash;
        }

        for index in &route.index {
            let Some(parts) = request_components(index) else {
                continue;
            };
            let mut inner = components.to_vec();
            inner.extend(parts);

            if let Resolved::File(found) = resolve(route, &inner, false) {
                return Resolved::File(found);
            }
        }

        return Resolved::Nothing;
    }

    if trailing_slash {
        return Resolved::Nothing;
    }

    let name = route.root.path().join(&rest);

    match Found::from_opened(opened, name, components.join("/")) {
        Some(found) => Resolved::File(found),
        None => Resolved::Nothing,
    }
}

/// Whether each name in the request is an entry of its directory exactly
/// as written, in case and in form, which keeps a case-insensitive file
/// system from answering to names the request did not use. A symbolic
/// link is matched by its own name, not its target's.
fn same_names(root: &Path, components: &[String]) -> bool {
    let mut directory = root.to_path_buf();

    for name in components {
        if !stored_as_written(&directory, name) {
            return false;
        }

        directory.push(name);
    }

    true
}

/// Whether a directory's entry is stored under the name as written,
/// asked of the entry alone: macOS reports the name an entry is stored
/// under, on every file system it mounts.
#[cfg(target_os = "macos")]
fn stored_as_written(directory: &Path, name: &str) -> bool {
    use std::os::unix::ffi::OsStrExt as _;

    let Ok(path) = std::ffi::CString::new(directory.join(name).as_os_str().as_bytes()) else {
        return false;
    };

    // SAFETY: an all-zero attrlist is valid; the fields that matter are
    // set below.

    let mut wanted: libc::attrlist = unsafe { std::mem::zeroed() };
    wanted.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    wanted.commonattr = libc::ATTR_CMN_NAME;

    // The answer is its own length, then an attrreference_t (the name's
    // offset from the attrreference_t, and its length with the closing
    // NUL), then the name.

    let mut answer = [0u8; 12 + 1024];

    // SAFETY: the path is NUL-terminated and the answer is as long as
    // its length says.

    let result = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut wanted).cast(),
            answer.as_mut_ptr().cast(),
            answer.len(),
            libc::FSOPT_NOFOLLOW,
        )
    };

    if result != 0 {
        return false;
    }

    let word = |at: usize| {
        u32::from_ne_bytes([answer[at], answer[at + 1], answer[at + 2], answer[at + 3]]) as usize
    };
    let start = 4 + word(4);
    let end = start + word(8).saturating_sub(1);
    answer.get(start..end) == Some(name.as_bytes())
}

/// Whether a directory's entry is stored under the name as written. On
/// a Linux file system that keeps names as given, the canonical lookup
/// has already matched the name exactly, unless the directory folds case
/// (the casefold attribute of ext4, F2FS and tmpfs, which an overlay
/// passes on); any other file system's listing is read.
#[cfg(target_os = "linux")]
fn stored_as_written(directory: &Path, name: &str) -> bool {
    !folds_names(directory) || listed(directory, name)
}

/// Whether a directory may answer to a name other than as written:
/// true unless its file system is known to keep names as given.
#[cfg(target_os = "linux")]
fn folds_names(directory: &Path) -> bool {
    use std::os::fd::AsRawFd as _;

    /// FS_CASEFOLD_FL in linux/fs.h.
    const CASEFOLD: libc::c_int = 0x4000_0000;

    let Ok(file) = std::fs::File::open(directory) else {
        return true;
    };

    // SAFETY: an all-zero statfs is valid for fstatfs to fill.

    let mut system: libc::statfs = unsafe { std::mem::zeroed() };

    // SAFETY: the descriptor is open and the statfs is as large as its
    // type says.

    let result = unsafe { libc::fstatfs(file.as_raw_fd(), &raw mut system) };

    if result != 0 {
        return true;
    }

    let kind = system.f_type as u32;
    let is = |magic| kind == magic as u32;

    if is(libc::BTRFS_SUPER_MAGIC) || is(libc::XFS_SUPER_MAGIC) {
        return false;
    }

    if !(is(libc::EXT4_SUPER_MAGIC)
        || is(libc::F2FS_SUPER_MAGIC)
        || is(libc::TMPFS_MAGIC)
        || is(libc::OVERLAYFS_SUPER_MAGIC))
    {
        return true;
    }

    let mut flags: libc::c_int = 0;

    // SAFETY: FS_IOC_GETFLAGS writes an int through the pointer, and the
    // descriptor is open.

    let result = unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &raw mut flags) };
    result != 0 || flags & CASEFOLD != 0
}

/// Whether a directory's entry is stored under the name as written, read
/// from the directory's listing where nothing cheaper says.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn stored_as_written(directory: &Path, name: &str) -> bool {
    listed(directory, name)
}

/// Whether a directory's listing holds the name exactly as written.
#[cfg(not(target_os = "macos"))]
fn listed(directory: &Path, name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    let wanted = std::ffi::OsStr::new(name);

    entries
        .flatten()
        .any(|entry| entry.file_name().as_os_str() == wanted)
}

/// The response for a file: conditional requests, ranges, precompressed
/// variants and cache headers.
async fn respond(
    route: Option<&StaticRoute>,
    method: &Method,
    headers: &HeaderMap,
    found: Found,
) -> Outcome {
    let etag = etag(&found);
    let modified = found.modified.map(httpdate::fmt_http_date);
    let mut base = HeaderMap::new();
    base.insert(SERVER, HeaderValue::from_static("muru"));
    base.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    if let Ok(value) = HeaderValue::from_str(&etag) {
        base.insert(ETAG, value);
    }

    if let Some(value) = modified
        .as_deref()
        .and_then(|text| HeaderValue::from_str(text).ok())
    {
        base.insert(LAST_MODIFIED, value);
    }

    if let Some(value) = route.and_then(|route| cache_control(route, &found.relative)) {
        base.insert(CACHE_CONTROL, value);
    }

    // Conditional requests (RFC 9110 section 13): a matching ETag or an
    // unchanged modification time is answered 304 without a body.

    if not_modified(headers, &etag, found.modified) {
        let mut response = Response::new(empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        *response.headers_mut() = base;
        return Outcome::Served {
            response,
            status: 304,
            reason: "static",
            bytes: 0,
        };
    }

    let content_type = content_type(&found.name);
    base.insert(CONTENT_TYPE, content_type);

    // A range request is answered from the file itself; otherwise a
    // precompressed variant next to the file is preferred when the
    // client takes its encoding.

    let range = headers
        .get(RANGE)
        .and_then(|value| value.to_str().ok())
        .filter(|_| if_range_holds(headers, &etag, modified.as_deref()))
        .and_then(|value| parse_range(value, found.length));

    let Found {
        file,
        length: whole,
        variant,
        ..
    } = found;

    match range {
        Some(Range::Unsatisfiable) => {
            let mut response = Response::new(empty());
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            *response.headers_mut() = base;

            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{whole}")) {
                response.headers_mut().insert(CONTENT_RANGE, value);
            }

            response
                .headers_mut()
                .insert(CONTENT_LENGTH, HeaderValue::from(0));
            return Outcome::Served {
                response,
                status: 416,
                reason: "range_not_satisfiable",
                bytes: 0,
            };
        }
        Some(Range::Bytes(start, end)) => {
            let length = end - start + 1;

            let mut response = match body_of(file, start, length, method).await {
                Ok(body) => Response::new(body),
                Err(error) => return unreadable(error),
            };

            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
            *response.headers_mut() = base;

            if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{whole}")) {
                response.headers_mut().insert(CONTENT_RANGE, value);
            }

            response
                .headers_mut()
                .insert(CONTENT_LENGTH, HeaderValue::from(length));
            return Outcome::Served {
                response,
                status: 206,
                reason: "static",
                bytes: length,
            };
        }
        None => {}
    }

    let (file, length, encoding) = match variant {
        Some(variant) => (variant.file, variant.length, Some(variant.encoding)),
        None => (file, whole, None),
    };

    let mut response = match body_of(file, 0, length, method).await {
        Ok(body) => Response::new(body),
        Err(error) => return unreadable(error),
    };

    *response.headers_mut() = base;
    response
        .headers_mut()
        .insert(CONTENT_LENGTH, HeaderValue::from(length));

    if let Some(encoding) = encoding {
        response
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static(encoding.token()));
        response
            .headers_mut()
            .insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }

    Outcome::Served {
        response,
        status: 200,
        reason: "static",
        bytes: length,
    }
}

/// A precompressed variant of the file (`.br`, `.zst` or `.gz`) in one
/// of the `accepted` encodings, in their order, opened beneath the root
/// the file was. On the blocking pool.
pub(crate) fn precompressed(root: &Root, rest: &Path, accepted: &[Encoding]) -> Option<Variant> {
    for encoding in accepted {
        let mut candidate = rest.as_os_str().to_owned();
        candidate.push(".");
        candidate.push(suffix(*encoding));

        if let Ok(opened) = root.open(Path::new(&candidate))
            && opened.metadata.is_file()
        {
            return Some(Variant {
                length: opened.metadata.len(),
                file: opened.file,
                encoding: *encoding,
            });
        }
    }

    None
}

/// The suffix a file precompressed in an encoding has.
pub(crate) fn suffix(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Br => "br",
        Encoding::Zstd => "zst",
        Encoding::Gzip => "gz",
    }
}

/// The file's bytes from `start` for `length`, or an empty body for HEAD.
/// The first chunk is read on the blocking pool before the response
/// starts, so a file that cannot be read is known by then; a file no
/// larger than a chunk is sent whole, and a larger one streamed, a chunk
/// per call. The file was opened when it was found, and is never opened
/// again by its name.
async fn body_of(
    file: std::fs::File,
    start: u64,
    length: u64,
    method: &Method,
) -> std::io::Result<ResponseBody> {
    if method == Method::HEAD {
        return Ok(empty());
    }

    let (file, first) = tokio::task::spawn_blocking(move || {
        let mut file = file;

        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start))?;
        }

        let first = read_chunk(&mut file, length)?;
        Ok::<_, std::io::Error>((file, first))
    })
    .await
    .map_err(std::io::Error::other)??;

    let remaining = length - first.len() as u64;

    if remaining == 0 || first.is_empty() {
        return Ok(Full::new(first)
            .map_err(|never| match never {})
            .boxed_unsync());
    }

    let rest = futures::stream::try_unfold((file, remaining), |(mut file, remaining)| async move {
        if remaining == 0 {
            return Ok(None);
        }

        let (file, chunk) = tokio::task::spawn_blocking(move || {
            let chunk = read_chunk(&mut file, remaining)?;
            Ok::<_, std::io::Error>((file, chunk))
        })
        .await
        .map_err(std::io::Error::other)??;

        if chunk.is_empty() {
            return Ok(None);
        }

        let remaining = remaining - chunk.len() as u64;
        Ok(Some((Frame::data(chunk), (file, remaining))))
    });
    let first = futures::stream::once(async move { Ok::<_, std::io::Error>(Frame::data(first)) });
    let stream = futures::StreamExt::chain(first, rest);

    Ok(StreamBody::new(stream)
        .map_err(|error: std::io::Error| Box::new(error) as crate::BoxError)
        .boxed_unsync())
}

/// Up to a chunk of `file`, at most `remaining` bytes; empty at its end.
pub(crate) fn read_chunk(file: &mut std::fs::File, remaining: u64) -> std::io::Result<Bytes> {
    let wanted = remaining.min(CHUNK as u64);
    let mut chunk = Vec::with_capacity(usize::try_from(wanted).unwrap_or(CHUNK));
    file.take(wanted).read_to_end(&mut chunk)?;
    Ok(Bytes::from(chunk))
}

/// A file that was found but could not be opened: a 404 rather than a
/// 500, since to the client it is as good as absent.
fn unreadable(error: std::io::Error) -> Outcome {
    tracing::warn!(%error, "a static file could not be read");
    Outcome::Fallback
}

/// A redirect to the slash form of a directory.
fn redirect(location: &str) -> Outcome {
    let mut response = Response::new(empty());
    *response.status_mut() = StatusCode::MOVED_PERMANENTLY;
    let headers = response.headers_mut();

    if let Ok(value) = HeaderValue::from_str(location) {
        headers.insert(LOCATION, value);
    }

    headers.insert(CONTENT_LENGTH, HeaderValue::from(0));
    headers.insert(SERVER, HeaderValue::from_static("muru"));
    Outcome::Served {
        response,
        status: 301,
        reason: "redirect_slash",
        bytes: 0,
    }
}

/// The 405 for a method files do not answer.
pub fn method_not_allowed() -> Response<ResponseBody> {
    let mut response = Response::new(empty());
    *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
    let headers = response.headers_mut();
    headers.insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(0));
    headers.insert(SERVER, HeaderValue::from_static("muru"));
    response
}

fn empty() -> ResponseBody {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// A strong validator from the file's length and modification time.
fn etag(found: &Found) -> String {
    let modified = found
        .modified
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    format!("\"{:x}-{:x}\"", found.length, modified)
}

/// Whether the request's validators say the client's copy is current.
fn not_modified(headers: &HeaderMap, etag: &str, modified: Option<SystemTime>) -> bool {
    if let Some(value) = headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    {
        return value.split(',').any(|candidate| {
            let candidate = candidate.trim();
            candidate == "*" || candidate.trim_start_matches("W/") == etag
        });
    }

    match (
        headers
            .get(IF_MODIFIED_SINCE)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| httpdate::parse_http_date(text).ok()),
        modified,
    ) {
        (Some(since), Some(modified)) => {
            // HTTP dates have whole seconds.

            let modified = modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(d.as_secs()))
                .unwrap_or(modified);
            modified <= since
        }
        _ => false,
    }
}

/// Whether an If-Range precondition, when there is one, still holds, so
/// a range may be served rather than the whole file.
fn if_range_holds(headers: &HeaderMap, etag: &str, modified: Option<&str>) -> bool {
    let Some(value) = headers.get(IF_RANGE).and_then(|value| value.to_str().ok()) else {
        return true;
    };
    let value = value.trim();

    if value.starts_with('"') || value.starts_with("W/") {
        return value == etag;
    }

    modified == Some(value)
}

/// A single byte range of a file.
enum Range {
    Bytes(u64, u64),
    Unsatisfiable,
}

/// Parse `bytes=a-b`, `bytes=a-` or `bytes=-n`; several ranges are
/// served whole, as the whole file, by returning none.
fn parse_range(value: &str, length: u64) -> Option<Range> {
    let spec = value.trim().strip_prefix("bytes=")?;

    if spec.contains(',') || length == 0 {
        return if length == 0 {
            Some(Range::Unsatisfiable)
        } else {
            None
        };
    }

    let (start, end) = spec.split_once('-')?;
    let (start, end) = (start.trim(), end.trim());

    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;

        if suffix == 0 {
            return Some(Range::Unsatisfiable);
        }

        let start = length.saturating_sub(suffix);
        return Some(Range::Bytes(start, length - 1));
    }

    let start: u64 = start.parse().ok()?;

    if start >= length {
        return Some(Range::Unsatisfiable);
    }

    let end: u64 = if end.is_empty() {
        length - 1
    } else {
        end.parse::<u64>().ok()?.min(length - 1)
    };

    if end < start {
        return None;
    }

    Some(Range::Bytes(start, end))
}

/// The content type from the file's name, with a charset for text.
pub(crate) fn content_type(path: &Path) -> HeaderValue {
    let guess = mime_guess::from_path(path).first_or_octet_stream();

    let text = if guess.type_() == mime_guess::mime::TEXT {
        format!("{guess}; charset=utf-8")
    } else {
        guess.to_string()
    };

    HeaderValue::from_str(&text)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
}

/// The Cache-Control header for a file, from the route's cache table.
fn cache_control(route: &StaticRoute, relative: &str) -> Option<HeaderValue> {
    let max_age = route.cache.max_age?;

    if route
        .cache
        .except
        .as_ref()
        .is_some_and(|except| except.is_match(relative))
    {
        return Some(HeaderValue::from_static("no-cache"));
    }

    let text = if route.cache.immutable {
        format!("public, max-age={max_age}, immutable")
    } else {
        format!("public, max-age={max_age}")
    };

    HeaderValue::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_that_is_not_there_serves_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        let route = StaticRoute::new(&Settings {
            directory: scratch.path().join("collected").to_str().unwrap(),
            index: &[],
            fallback_file: "",
            cache_max_age_s: 0,
            cache_immutable: false,
            cache_except: &[],
            no_redirect_slash: false,
            case_insensitive: false,
            owner: None,
        })
        .unwrap();

        // The lines the request would log are caught, to see that there
        // are none.

        let written = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&written);
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || Caught(Arc::clone(&sink)))
            .finish();

        let resolved = tracing::subscriber::with_default(subscriber, || {
            resolve(&route, &["app.css".to_owned()], false)
        });

        assert!(matches!(resolved, Resolved::Nothing));
        assert!(
            written.lock().unwrap().is_empty(),
            "{}",
            String::from_utf8_lossy(&written.lock().unwrap())
        );
    }

    /// A writer that keeps what a subscriber writes.
    struct Caught(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Caught {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn paths_are_normalised_and_hidden_or_climbing_ones_refused() {
        assert_eq!(
            request_components("a/b/c.txt").unwrap(),
            vec!["a", "b", "c.txt"]
        );
        assert_eq!(request_components("a//./b/").unwrap(), vec!["a", "b"]);
        assert_eq!(
            request_components("caf%C3%A9.txt").unwrap(),
            vec!["café.txt"]
        );
        assert!(request_components("a/../b").is_none());
        assert!(request_components(".git/config").is_none());
        assert!(request_components("a/.hidden").is_none());
        assert!(request_components("a%00b").is_none());
    }

    #[test]
    fn ranges_follow_the_syntax() {
        assert!(matches!(
            parse_range("bytes=0-4", 100),
            Some(Range::Bytes(0, 4))
        ));
        assert!(matches!(
            parse_range("bytes=90-", 100),
            Some(Range::Bytes(90, 99))
        ));
        assert!(matches!(
            parse_range("bytes=-10", 100),
            Some(Range::Bytes(90, 99))
        ));
        assert!(matches!(
            parse_range("bytes=0-500", 100),
            Some(Range::Bytes(0, 99))
        ));
        assert!(matches!(
            parse_range("bytes=100-", 100),
            Some(Range::Unsatisfiable)
        ));
        assert!(parse_range("bytes=0-1,5-6", 100).is_none());
        assert!(parse_range("items=0-1", 100).is_none());
    }

    #[test]
    fn content_types_come_from_the_name() {
        assert_eq!(
            content_type(Path::new("a.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            content_type(Path::new("a.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("a.png")), "image/png");
        assert_eq!(content_type(Path::new("a")), "application/octet-stream");
    }
}
