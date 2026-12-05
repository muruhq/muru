//! `muructl source list`, `muructl source pack` and `muructl source
//! stored` (section 8.8, ADRs 0105 and 0119, issues 1147 and 865):
//! which files are a project's source, the archive of them that a
//! daemon is sent, and what a daemon's source store holds.
//!
//! The archive is a plain tar whose bytes depend on nothing but the
//! names, contents, kinds and executable bits of the files in it, so
//! the same tree gives the same archive on any machine and its SHA-256
//! names the source.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::{Args, Subcommand};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use muru_controller::client;
use muru_controller::sources::link_stays_inside;
use muru_proto::admin::v1 as pb;

use crate::admin::{JsonArgs, SocketArgs};

/// The time every entry of an archive carries, 2000-01-01T00:00:00Z: a
/// fixed one, so the archive does not change with a checkout's, and one
/// late enough for every tool that reads the unpacked files (a zip file,
/// which a wheel is, holds no time before 1980).
const ENTRY_TIME: u64 = 946_684_800;

/// The mode of a packed file that is not executable, and of one that is.
const FILE_MODES: (u32, u32) = (0o644, 0o755);

#[derive(Subcommand)]
pub enum SourceCommand {
    /// List the files of a project's source: what muructl source pack
    /// would put in the archive.
    List(ListArgs),

    /// Write a project's source as an archive, the same bytes for the
    /// same files, and report its digest, its size and the git commit
    /// the source is at.
    Pack(PackArgs),

    /// List the sources a daemon holds: the archives uploaded to it
    /// and unpacked, which releases deployed as snapshots run from.
    Stored(StoredArgs),
}

/// What `muructl source stored` takes.
#[derive(Args)]
pub struct StoredArgs {
    /// The application whose stored sources to list (default: those of
    /// every application).
    app: Option<String>,

    #[command(flatten)]
    socket: SocketArgs,

    #[command(flatten)]
    output: JsonArgs,
}

/// Which files are the source, as both commands take it.
#[derive(Args)]
pub struct SelectArgs {
    /// The project's directory (default: the current directory).
    #[arg(value_name = "DIR")]
    dir: Option<PathBuf>,

    /// Pack these files although .gitignore leaves them out, as a glob
    /// against paths relative to the project, such as 'staticfiles/**'.
    /// Repeatable, and added to the project's pack table.
    #[arg(long, value_name = "GLOB")]
    include: Vec<String>,

    /// Leave these files out, as a glob against paths relative to the
    /// project, such as 'tests/**'. Repeatable, and added to the
    /// project's pack table.
    #[arg(long, value_name = "GLOB")]
    exclude: Vec<String>,

    /// Pack what .gitignore leaves out too. What is never packed stays
    /// out: .git, virtual environments, bytecode caches and
    /// muru.local.toml.
    #[arg(long)]
    include_ignored: bool,
}

/// What `muructl source list` takes.
#[derive(Args)]
pub struct ListArgs {
    #[command(flatten)]
    select: SelectArgs,

    /// Print the files as one JSON document, each with its size and
    /// mode.
    #[arg(long)]
    json: bool,
}

/// What `muructl source pack` takes.
#[derive(Args)]
pub struct PackArgs {
    #[command(flatten)]
    select: SelectArgs,

    /// The file to write the archive to, or - for standard output.
    #[arg(short, long, value_name = "FILE")]
    output: PathBuf,

    /// Fill no commit, ref or dirty flag from the git checkout the
    /// directory is in.
    #[arg(long)]
    no_git_metadata: bool,

    /// Print what was packed as one JSON document: the digest, the
    /// size, the number of files and the git metadata. Not with the
    /// archive on standard output.
    #[arg(long)]
    json: bool,
}

/// One file of a source.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Entry {
    /// Its path relative to the project, with `/` between the parts.
    path: String,
    /// Its size in bytes; 0 for a symbolic link.
    size: u64,
    /// Its mode in the archive, in octal: `644`, `755` for a file its
    /// owner may execute, or `777` for a symbolic link.
    mode: String,
    /// Where a symbolic link leads, as the link holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
}

/// What a project adds to and takes from its source.
struct Rules {
    include: GlobSet,
    exclude: GlobSet,
    include_ignored: bool,
    /// A file never packed, whatever the rules: the archive being
    /// written, when it is written inside the project.
    never: Option<PathBuf>,
}

/// The patterns as one set.
fn globs(patterns: &[String]) -> anyhow::Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();

    for pattern in patterns {
        builder.add(Glob::new(pattern).with_context(|| format!("invalid pattern {pattern:?}"))?);
    }

    Ok(builder.build()?)
}

/// Whether a set matches a path or a directory above it, so that a
/// pattern naming a directory takes everything in it.
fn matches(set: &GlobSet, relative: &Path) -> bool {
    relative
        .ancestors()
        .take_while(|ancestor| !ancestor.as_os_str().is_empty())
        .any(|ancestor| set.is_match(ancestor))
}

/// Whether an entry of the walk is never part of a source: `.git`, a
/// virtual environment (a directory holding `pyvenv.cfg`, or named
/// `.venv`), a bytecode cache and compiled bytecode, and the project's
/// own muru.local.toml.
fn never_packed(entry: &ignore::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy();
    let directory = entry.file_type().is_some_and(|kind| kind.is_dir());

    if name == ".git" {
        return true;
    }

    if directory {
        return name == "__pycache__"
            || name == ".venv"
            || entry.path().join("pyvenv.cfg").is_file();
    }

    name.ends_with(".pyc")
        || name.ends_with(".pyo")
        || (entry.depth() == 1 && name == muru_config::LOCAL_FILE)
}

/// One walk of the project, with or without the ignore files, adding
/// what it finds and `keep` accepts to `found`.
fn walk(
    root: &Path,
    ignore_files: bool,
    rules: &Rules,
    keep: impl Fn(&Path) -> bool,
    found: &mut BTreeMap<String, Entry>,
) -> anyhow::Result<()> {
    // A project kept in a directory an enclosing repository ignores as
    // a whole is walked by its own ignore files alone, as the reload
    // watcher walks it.

    let parents = !crate::watch::ignored_by_enclosing(root);

    let walker = WalkBuilder::new(root)
        .hidden(false)
        .ignore(false)
        .git_global(false)
        .git_ignore(ignore_files)
        .git_exclude(ignore_files)
        .require_git(false)
        .parents(ignore_files && parents)
        .follow_links(false)
        .filter_entry(|entry| !never_packed(entry))
        .build();

    for entry in walker {
        let entry = entry.with_context(|| format!("reading {}", root.display()))?;
        let Some(kind) = entry.file_type() else {
            continue;
        };

        // Directories are not entries: one exists in the archive by
        // holding a file. Sockets, pipes and devices are not source.

        if entry.depth() == 0 || !(kind.is_file() || kind.is_symlink()) {
            continue;
        }

        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap_or(path);

        if matches(&rules.exclude, relative)
            || !keep(relative)
            || rules.never.as_deref() == Some(path)
        {
            continue;
        }

        let name = relative
            .to_str()
            .with_context(|| format!("{} is not a UTF-8 name", path.display()))?
            .to_owned();

        let entry = if kind.is_symlink() {
            let target = std::fs::read_link(path)
                .with_context(|| format!("reading the link {}", path.display()))?;

            anyhow::ensure!(
                link_stays_inside(relative, &target),
                "{name} is a symbolic link to {}, outside the project, which no archive of the \
                 source can hold; leave it out with --exclude or the project's pack table",
                target.display()
            );

            Entry {
                path: name.clone(),
                size: 0,
                mode: "777".to_owned(),
                link: Some(
                    target
                        .to_str()
                        .with_context(|| format!("the link {name} does not lead to a UTF-8 name"))?
                        .to_owned(),
                ),
            }
        } else {
            let metadata = entry
                .metadata()
                .with_context(|| format!("reading {}", path.display()))?;
            let executable = metadata.permissions().mode() & 0o100 != 0;

            Entry {
                path: name.clone(),
                size: metadata.len(),
                mode: format!(
                    "{:o}",
                    if executable {
                        FILE_MODES.1
                    } else {
                        FILE_MODES.0
                    }
                ),
                link: None,
            }
        };

        found.insert(name, entry);
    }

    Ok(())
}

/// The files of the source in `root`, in the order of the archive: by
/// path, as bytes.
fn select_files(root: &Path, rules: &Rules) -> anyhow::Result<Vec<Entry>> {
    let mut found = BTreeMap::new();

    // What the ignore files leave in, then what the project asks for of
    // what they leave out.

    walk(root, true, rules, |_| true, &mut found)?;

    if rules.include_ignored || !rules.include.is_empty() {
        walk(
            root,
            false,
            rules,
            |relative| rules.include_ignored || matches(&rules.include, relative),
            &mut found,
        )?;
    }

    Ok(found.into_values().collect())
}

/// The project's directory and the rules for it: the pack table of its
/// settings when it has some, then the flags.
fn rules(args: &SelectArgs, never: Option<PathBuf>) -> anyhow::Result<(PathBuf, Rules)> {
    let dir = args.dir.clone().unwrap_or_else(|| PathBuf::from("."));

    let root = std::fs::canonicalize(&dir)
        .with_context(|| format!("{} is not a directory that can be read", dir.display()))?;

    anyhow::ensure!(root.is_dir(), "{} is not a directory", dir.display());

    let table = muru_config::load_project(&root)?
        .and_then(|(_, table)| table.pack)
        .unwrap_or_default();

    let join = |table: &[String], flags: &[String]| [table, flags].concat();

    let rules = Rules {
        include: globs(&join(&table.include, &args.include))?,
        exclude: globs(&join(&table.exclude, &args.exclude))?,
        include_ignored: args.include_ignored,
        never,
    };

    Ok((root, rules))
}

/// What a list reports.
#[derive(Debug, serde::Serialize)]
struct Listed {
    /// The project's directory.
    project: PathBuf,
    /// How many files the source holds.
    count: usize,
    /// What they hold together, in bytes.
    size: u64,
    /// The files, in the order of the archive.
    files: Vec<Entry>,
}

/// `muructl source list`.
pub fn list(args: &ListArgs) -> anyhow::Result<()> {
    let (root, rules) = rules(&args.select, None)?;
    let files = select_files(&root, &rules)?;

    if args.json {
        let listed = Listed {
            project: root,
            count: files.len(),
            size: files.iter().map(|file| file.size).sum(),
            files,
        };
        println!("{}", serde_json::to_string_pretty(&listed)?);
        return Ok(());
    }

    // A reader that takes only the start of the list, as `head` does,
    // ends the command as it ends any that only prints.

    let mut out = std::io::stdout().lock();

    for file in &files {
        writeln!(out, "{}", file.path).inspect_err(muru_common::log::reader_gone)?;
    }

    Ok(())
}

/// A writer that passes everything on, counting it and taking its
/// SHA-256 on the way.
struct Digesting<W> {
    inner: W,
    context: ring::digest::Context,
    written: u64,
}

impl<W: Write> Write for Digesting<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let count = self.inner.write(buffer)?;
        self.context.update(&buffer[..count]);
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// A reader that counts what it gave.
struct Counting<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        Ok(count)
    }
}

/// A header with nothing of the machine in it: no owner, no names, and
/// the one time every entry has.
fn header(kind: tar::EntryType, mode: u32, size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(ENTRY_TIME);
    header.set_size(size);
    header
}

/// Write the archive of `files`, which are in `root`, to `out`, and
/// give its size and its SHA-256 in hexadecimal.
fn write_archive(root: &Path, files: &[Entry], out: impl Write) -> anyhow::Result<(u64, String)> {
    let digesting = Digesting {
        inner: out,
        context: ring::digest::Context::new(&ring::digest::SHA256),
        written: 0,
    };

    let mut builder = tar::Builder::new(digesting);
    builder.mode(tar::HeaderMode::Complete);

    for file in files {
        let mode = u32::from_str_radix(&file.mode, 8).unwrap_or(FILE_MODES.0);

        if let Some(target) = &file.link {
            let mut header = header(tar::EntryType::Symlink, mode, 0);

            builder
                .append_link(&mut header, &file.path, target)
                .with_context(|| format!("packing {}", file.path))?;

            continue;
        }

        // The size was read with the list. A file that is another size
        // by now would leave an archive nothing can read.

        let path = root.join(&file.path);
        let opened =
            std::fs::File::open(&path).with_context(|| format!("reading {}", path.display()))?;

        let mut reader = Counting {
            inner: (&opened).take(file.size),
            read: 0,
        };
        let mut header = header(tar::EntryType::Regular, mode, file.size);

        builder
            .append_data(&mut header, &file.path, &mut reader)
            .with_context(|| format!("packing {}", file.path))?;

        let size_now = opened
            .metadata()
            .with_context(|| format!("reading {}", path.display()))?
            .len();

        anyhow::ensure!(
            reader.read == file.size && size_now == file.size,
            "{} changed while it was packed; pack again",
            file.path
        );
    }

    let mut digesting = builder.into_inner().context("finishing the archive")?;
    digesting.flush().context("writing the archive")?;

    let digest = digesting
        .context
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    Ok((digesting.written, digest))
}

/// A project's source packed for a daemon's source store: the archive
/// `muructl source pack` would write of it, in a temporary file that
/// goes when this does.
pub(crate) struct Snapshot {
    /// The project's directory.
    pub root: PathBuf,
    /// The archive's SHA-256, as `sha256:` and 64 hexadecimal digits.
    pub digest: String,
    /// The archive's size in bytes.
    pub size: u64,
    /// The files it holds.
    pub files: Vec<Entry>,
    archive: tempfile::NamedTempFile,
}

/// How much of an archive one message of an upload carries.
const CHUNK: usize = 1 << 20;

impl Snapshot {
    /// Pack the project in `root` by its own pack table, as `muructl
    /// source pack` with no flags does.
    pub fn pack(root: &Path) -> anyhow::Result<Self> {
        let select = SelectArgs {
            dir: Some(root.to_path_buf()),
            include: Vec::new(),
            exclude: Vec::new(),
            include_ignored: false,
        };
        let (root, rules) = rules(&select, None)?;
        let files = select_files(&root, &rules)?;

        anyhow::ensure!(
            !files.is_empty(),
            "{} holds no file to pack",
            root.display()
        );

        let mut archive = tempfile::NamedTempFile::new().context("writing the archive")?;
        let (size, digest) = write_archive(&root, &files, std::io::BufWriter::new(&mut archive))?;

        Ok(Self {
            root,
            digest: format!("sha256:{digest}"),
            size,
            files,
            archive,
        })
    }

    /// What the files hold together, in bytes.
    pub fn files_size(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    /// Whether the archive holds the file `relative`, or a file under
    /// the directory it names.
    pub fn holds(&self, relative: &Path) -> bool {
        self.files
            .iter()
            .any(|file| Path::new(&file.path).starts_with(relative))
    }

    /// Have the daemon hold the source for `app`: asked first whether
    /// it does, and sent the archive when it does not.
    pub async fn store(
        &self,
        client: &mut pb::admin_client::AdminClient<tonic::transport::Channel>,
        app: &str,
    ) -> anyhow::Result<pb::StoredSource> {
        use pb::store_source_request::Part;

        let header = pb::StoreSourceHeader {
            app: app.to_owned(),
            digest: self.digest.clone(),
            size: self.size,
            packed_from: self.root.display().to_string(),
            check: true,
        };
        let first = |header: pb::StoreSourceHeader| pb::StoreSourceRequest {
            part: Some(Part::Header(header)),
        };

        let held = client
            .store_source(tokio_stream::once(first(header.clone())))
            .await
            .map_err(crate::admin::explain)?
            .into_inner();

        if held.held {
            return Ok(held);
        }

        // The archive is read as it is sent, a chunk to a message.

        let mut file = self.archive.reopen().context("reading the archive")?;
        let (sender, receiver) = tokio::sync::mpsc::channel(4);

        sender
            .send(first(pb::StoreSourceHeader {
                check: false,
                ..header
            }))
            .await
            .ok();

        let reading = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            loop {
                let mut chunk = vec![0; CHUNK];
                let count = file.read(&mut chunk)?;

                if count == 0 {
                    return Ok(());
                }

                chunk.truncate(count);

                let message = pb::StoreSourceRequest {
                    part: Some(Part::Chunk(chunk)),
                };

                if sender.blocking_send(message).is_err() {
                    return Ok(());
                }
            }
        });

        let stored = client
            .store_source(tokio_stream::wrappers::ReceiverStream::new(receiver))
            .await
            .map_err(crate::admin::explain)?
            .into_inner();

        reading
            .await
            .context("reading the archive")?
            .context("reading the archive")?;

        Ok(stored)
    }
}

/// `muructl source stored`.
pub async fn stored(args: StoredArgs) -> anyhow::Result<()> {
    let mut client = client::connect(&args.socket.endpoint()?).await?;
    let answer = client
        .list_stored_sources(pb::ListStoredSourcesRequest {
            app: args.app.clone().unwrap_or_default(),
        })
        .await
        .map_err(crate::admin::explain)?
        .into_inner();

    if args.output.json {
        return crate::admin::print_answer(&answer);
    }

    if answer.sources.is_empty() {
        match &args.app {
            Some(app) => println!("muru: the daemon holds no source for {app}"),
            None => println!("muru: the daemon holds no sources"),
        }

        return Ok(());
    }

    let mut rows = vec![
        ["APP", "DIGEST", "FILES", "SIZE", "STORED", "RELEASES"]
            .map(str::to_owned)
            .to_vec(),
    ];

    for source in &answer.sources {
        rows.push(vec![
            source.app.clone(),
            short_digest(&source.digest),
            source.files.to_string(),
            crate::admin::human_size(source.disk_bytes),
            crate::admin::format_time(source.stored_unix_ms),
            if source.releases.is_empty() {
                "-".to_owned()
            } else {
                source.releases.join(", ")
            },
        ]);
    }

    crate::instances::print_table(&rows);

    println!(
        "total {} in {}",
        crate::admin::human_size(answer.sources.iter().map(|source| source.disk_bytes).sum()),
        answer.directory
    );

    Ok(())
}

/// A digest as a list shows it: `sha256:` and its first twelve digits,
/// which is how a commit is shortened.
pub(crate) fn short_digest(digest: &str) -> String {
    match digest.split_once(':') {
        Some((algorithm, hex)) if hex.len() > 12 => format!("{algorithm}:{}", &hex[..12]),
        _ => digest.to_owned(),
    }
}

/// What a pack reports.
#[derive(Debug, serde::Serialize)]
struct Packed {
    /// The project's directory.
    project: PathBuf,
    /// The file the archive was written to, as an absolute path.
    archive: PathBuf,
    /// What the archive is: `tar`.
    format: &'static str,
    /// The archive's SHA-256, as `sha256:` and 64 hexadecimal digits.
    digest: String,
    /// The archive's size in bytes.
    size: u64,
    /// How many files it holds.
    files: usize,
    /// What they hold together, in bytes.
    files_size: u64,
    /// `commit`, `ref` and `dirty` from the git checkout the project is
    /// in, as `muructl deploy` fills them; empty outside a checkout and
    /// with `--no-git-metadata`.
    metadata: BTreeMap<String, String>,
    /// Why nothing was filled from git, when a git command failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata_failure: Option<String>,
}

/// `muructl source pack`.
pub async fn pack(args: PackArgs) -> anyhow::Result<()> {
    let to_stdout = args.output.as_os_str() == "-";

    anyhow::ensure!(
        !(to_stdout && args.json),
        "--json prints on standard output, where -o - writes the archive; write the archive to a \
         file to have its report as JSON"
    );

    // The archive may be written into the project it packs, where it is
    // not part of the source. Its directory must exist either way.

    let output = if to_stdout {
        None
    } else {
        let absolute = std::path::absolute(&args.output)
            .with_context(|| format!("finding {}", args.output.display()))?;
        let name = absolute
            .file_name()
            .with_context(|| format!("{} is not a file's name", args.output.display()))?
            .to_owned();
        let parent = absolute.parent().unwrap_or(Path::new("/"));

        let parent = std::fs::canonicalize(parent)
            .with_context(|| format!("{} is not a directory", parent.display()))?;

        Some(parent.join(name))
    };

    let (root, rules) = rules(&args.select, output.clone())?;
    let files = select_files(&root, &rules)?;

    anyhow::ensure!(
        !files.is_empty(),
        "{} holds no file to pack",
        root.display()
    );

    // To a file: written beside it and moved into place, so a pack that
    // fails leaves no part of an archive under the name.

    let (size, digest) = match &output {
        None => write_archive(&root, &files, std::io::stdout().lock())?,
        Some(output) => {
            let parent = output.parent().unwrap_or(Path::new("/"));
            let mut partial = tempfile::NamedTempFile::new_in(parent)
                .with_context(|| format!("writing in {}", parent.display()))?;

            let written = write_archive(&root, &files, std::io::BufWriter::new(&mut partial))?;

            partial
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(FILE_MODES.0))
                .and_then(|()| partial.as_file().sync_all())
                .with_context(|| format!("writing {}", output.display()))?;

            partial
                .persist(output)
                .with_context(|| format!("writing {}", output.display()))?;

            written
        }
    };

    let filled = if args.no_git_metadata {
        crate::release_metadata::Filled::default()
    } else {
        crate::release_metadata::from_git(&root).await
    };

    let packed = Packed {
        project: root,
        archive: output.unwrap_or_else(|| PathBuf::from("-")),
        format: "tar",
        digest: format!("sha256:{digest}"),
        size,
        files: files.len(),
        files_size: files.iter().map(|file| file.size).sum(),
        metadata: filled.metadata,
        metadata_failure: filled.failure,
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&packed)?);
        return Ok(());
    }

    // With the archive on standard output, what is said goes to
    // standard error.

    let mut lines = vec![
        format!(
            "packed {} file(s), {} bytes, into {} ({} bytes)",
            packed.files,
            packed.files_size,
            packed.archive.display(),
            packed.size
        ),
        format!("digest {}", packed.digest),
    ];

    for (key, value) in crate::admin::metadata_in_order(&packed.metadata) {
        lines.push(format!("metadata {key} = {value}"));
    }

    if let Some(failure) = &packed.metadata_failure {
        lines.push(format!("nothing was filled from git: {failure}"));
    }

    for line in lines {
        if to_stdout {
            muru_common::muru_eprintln!("{line}");
        } else {
            muru_common::muru_println!("{line}");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn plain() -> Rules {
        Rules {
            include: GlobSet::empty(),
            exclude: GlobSet::empty(),
            include_ignored: false,
            never: None,
        }
    }

    fn paths(files: &[Entry]) -> Vec<&str> {
        files.iter().map(|file| file.path.as_str()).collect()
    }

    /// A project with something of everything that is and is not source.
    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        write(
            root,
            "pyproject.toml",
            "[tool.muru]\nentrypoint = 'shop:app'\n",
        );
        write(root, "shop/__init__.py", "app = None\n");
        write(root, "shop/templates/index.html", "<p>shop</p>\n");
        write(root, "manage.py", "#!/usr/bin/env python\n");
        std::fs::set_permissions(
            root.join("manage.py"),
            std::fs::Permissions::from_mode(0o750),
        )
        .unwrap();
        write(root, ".gitignore", "*.log\nstaticfiles/\n.env\n");
        write(root, ".env", "SECRET=1\n");
        write(root, "debug.log", "noise\n");
        write(root, "staticfiles/site.css", "body {}\n");
        write(root, "muru.local.toml", "[run]\nport = 9100\n");
        write(root, "muru.hosting.toml", "site = 'shop'\n");
        write(root, ".git/HEAD", "ref: refs/heads/main\n");
        write(root, ".venv/pyvenv.cfg", "home = /usr\n");
        write(root, ".venv/lib/site.py", "");
        write(root, "tools/env/pyvenv.cfg", "home = /usr\n");
        write(root, "tools/env/bin/python", "");
        write(root, "shop/__pycache__/__init__.cpython-313.pyc", "");
        write(root, "shop/stale.pyc", "");
        std::os::unix::fs::symlink("templates/index.html", root.join("shop/home.html")).unwrap();

        dir
    }

    #[test]
    fn the_source_is_the_projects_files_without_what_is_never_or_not_by_default_packed() {
        let dir = project();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let files = select_files(&root, &plain()).unwrap();

        assert_eq!(
            paths(&files),
            [
                ".gitignore",
                "manage.py",
                "muru.hosting.toml",
                "pyproject.toml",
                "shop/__init__.py",
                "shop/home.html",
                "shop/templates/index.html",
            ]
        );

        let by_path = |path: &str| files.iter().find(|file| file.path == path).unwrap();
        assert_eq!(by_path("manage.py").mode, "755");
        assert_eq!(by_path("pyproject.toml").mode, "644");
        assert_eq!(by_path("shop/home.html").mode, "777");
        assert_eq!(
            by_path("shop/home.html").link.as_deref(),
            Some("templates/index.html")
        );

        // The project adds to and takes from the list; what is never
        // packed stays out even when everything ignored is asked for.

        let rules = Rules {
            include: globs(&["staticfiles".to_owned()]).unwrap(),
            exclude: globs(&["*.html".to_owned(), "muru.hosting.toml".to_owned()]).unwrap(),
            ..plain()
        };

        assert_eq!(
            paths(&select_files(&root, &rules).unwrap()),
            [
                ".gitignore",
                "manage.py",
                "pyproject.toml",
                "shop/__init__.py",
                "staticfiles/site.css",
            ]
        );

        let rules = Rules {
            include_ignored: true,
            ..plain()
        };
        let all = select_files(&root, &rules).unwrap();

        assert!(paths(&all).contains(&".env") && paths(&all).contains(&"debug.log"));
        assert!(!paths(&all).iter().any(|path| {
            path.starts_with(".git/")
                || path.contains("pyvenv.cfg")
                || path.starts_with("tools/env")
                || path.ends_with(".pyc")
                || *path == "muru.local.toml"
        }));
    }

    #[test]
    fn the_same_files_give_the_same_bytes_whatever_their_times_and_owners() {
        let first = project();
        let second = project();

        // Another time on a file, and other bits than the owner's
        // executable one, change nothing.

        let file = std::fs::File::options()
            .write(true)
            .open(second.path().join("shop/__init__.py"))
            .unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        std::fs::set_permissions(
            second.path().join("pyproject.toml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        let archive = |dir: &tempfile::TempDir| {
            let root = std::fs::canonicalize(dir.path()).unwrap();
            let files = select_files(&root, &plain()).unwrap();
            let mut bytes = Vec::new();
            let (size, digest) = write_archive(&root, &files, &mut bytes).unwrap();
            assert_eq!(size, bytes.len() as u64);
            (bytes, digest)
        };

        let (bytes, digest) = archive(&first);
        let (again, same) = archive(&second);

        assert_eq!(digest, same);
        assert_eq!(bytes, again);
        assert_eq!(digest.len(), 64);

        // What is in it: the files in order, with no owner and one time.

        let mut unpacked = tar::Archive::new(bytes.as_slice());
        let mut seen = Vec::new();

        for entry in unpacked.entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header();

            assert_eq!(header.uid().unwrap(), 0);
            assert_eq!(header.gid().unwrap(), 0);
            assert_eq!(header.mtime().unwrap(), ENTRY_TIME);
            assert_eq!(header.username().unwrap(), Some(""));
            seen.push((
                entry.path().unwrap().to_string_lossy().into_owned(),
                header.mode().unwrap(),
                header.entry_type(),
            ));
        }

        assert_eq!(seen.len(), 7);
        assert_eq!(
            seen[1],
            ("manage.py".to_owned(), 0o755, tar::EntryType::Regular)
        );
        assert_eq!(
            seen[5],
            ("shop/home.html".to_owned(), 0o777, tar::EntryType::Symlink)
        );

        // A change to a file's content is another archive.

        write(second.path(), "shop/__init__.py", "app = 1\n");
        assert_ne!(archive(&second).1, digest);
    }

    #[test]
    fn a_link_out_of_the_project_is_refused_by_name() {
        assert!(link_stays_inside(Path::new("a/b"), Path::new("../c")));
        assert!(link_stays_inside(Path::new("a"), Path::new("b/../c")));
        assert!(!link_stays_inside(Path::new("a/b"), Path::new("../../c")));
        assert!(!link_stays_inside(Path::new("a"), Path::new("/etc/passwd")));

        let dir = project();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::os::unix::fs::symlink("/srv/media", root.join("media")).unwrap();

        let error = select_files(&root, &plain()).unwrap_err().to_string();
        assert!(
            error.starts_with("media is a symbolic link to /srv/media, outside the project"),
            "{error}"
        );

        let rules = Rules {
            exclude: globs(&["media".to_owned()]).unwrap(),
            ..plain()
        };
        assert!(select_files(&root, &rules).is_ok());
    }
}
