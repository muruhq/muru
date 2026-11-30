//! The places Muru provides an application (design specification
//! sections 4.9 and 13.8, issues 849 and 850, ADRs 0072 and 0073): its
//! data directory, shared by every release, with the media and uploads
//! parts Muru makes in it, and each release's own directory of built
//! static files; and the `media:` and `static:` forms that name them in
//! `sendfile_roots`, a static entry's `dir` and `--static`, beside
//! `source:` for the release's own source (issue 900).
//!
//! What may be served is checked here too: only media is ever served,
//! so the data directory, the uploads part and any directory containing
//! either can never be a file hint root or a static directory.
//!
//! Named places are here as well (issue 1030, ADR 0096): the directories
//! a project declares by name in `[tool.muru.places]`, the bindings each
//! way of running gives them, and their resolution, by reference, to
//! absolute paths. Configuration names one as `NAME:` or `NAME:SUBDIR`,
//! beside the places Muru provides.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The variable naming the application's data directory.
pub const DATA_VARIABLE: &str = "MURU_DATA_DIR";
/// The variable naming the media part, the one part ever served.
pub const MEDIA_VARIABLE: &str = "MURU_MEDIA_DIR";
/// The variable naming the uploads part, kept but never served.
pub const UPLOADS_VARIABLE: &str = "MURU_UPLOADS_DIR";
/// The variable naming the release's directory of built static files.
pub const STATIC_VARIABLE: &str = "MURU_STATIC_DIR";

/// Every variable of this module, which Muru alone sets: a value from
/// the release's own environment or an inherited one is replaced, or
/// removed where Muru has none to give.
pub const VARIABLES: [&str; 4] = [
    DATA_VARIABLE,
    MEDIA_VARIABLE,
    UPLOADS_VARIABLE,
    STATIC_VARIABLE,
];

/// What the variable naming a named place starts with (issue 1030): the
/// place's name in upper case follows.
pub const PLACE_VARIABLE_PREFIX: &str = "MURU_PLACE_";

/// What the variable `muructl serve` binds a named place with starts
/// with: the place's name in upper case follows.
pub const SERVE_PLACE_VARIABLE_PREFIX: &str = "MURU_SERVE_PLACE_";

/// The names a project's place cannot take: the places Muru provides,
/// and the other kinds configuration writes in the `kind:value` form.
pub const RESERVED_NAMES: [&str; 7] = [
    "source", "media", "static", "data", "uploads", "header", "unix",
];

/// Whether a variable is one of this module's, which Muru alone sets:
/// one of [`VARIABLES`] or a named place's.
pub fn is_variable(name: &str) -> bool {
    VARIABLES.contains(&name) || name.starts_with(PLACE_VARIABLE_PREFIX)
}

/// The variable a named place's directory is given in.
pub fn place_variable(name: &str) -> String {
    format!("{PLACE_VARIABLE_PREFIX}{}", name.to_ascii_uppercase())
}

/// Whether text has the form of a place's name: a lower-case identifier.
fn identifier(text: &str) -> bool {
    let mut bytes = text.bytes();

    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Whether text has the form of a place's name, one a project declares
/// or one Muru provides: what a template's `${place:NAME}` takes, with
/// nothing after the name.
pub fn is_name(text: &str) -> bool {
    identifier(text)
}

/// Check a name a project or a binding gives a place: a lower-case
/// identifier that is not reserved.
pub fn check_place_name(name: &str) -> Result<(), String> {
    if !identifier(name) {
        return Err(format!(
            "place {name:?}: a place's name is lower-case letters, digits and underscores, \
             starting with a letter"
        ));
    }

    if RESERVED_NAMES.contains(&name) {
        return Err(format!(
            "place {name:?}: the name is reserved; {} cannot name a place",
            RESERVED_NAMES.join(", ")
        ));
    }

    Ok(())
}

/// A reference as configuration writes it, `NAME:REST`: the name and
/// what follows the colon, or none for text that is a path. A lower-case
/// identifier followed by a colon is always a reference.
pub fn reference(text: &str) -> Option<(&str, &str)> {
    let (name, rest) = text.split_once(':')?;
    identifier(name).then_some((name, rest))
}

/// The media part's name in the data directory by default.
pub const MEDIA_PART: &str = "media";
/// The uploads part's name in the data directory by default.
pub const UPLOADS_PART: &str = "uploads";
/// The directory under the source `muructl serve` gives as the static
/// directory by default.
pub const SERVE_STATIC_DIR: &str = "staticfiles";

/// Where a refusal of a directory sends the reader.
pub const FILE_HINTS_GUIDE: &str =
    "https://docs.muruhq.dev/en/latest/howto/file-hints.html#what-a-hint-may-name";

/// An application's data directory and its two parts, each absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    /// `MURU_DATA_DIR`: never served.
    pub data: PathBuf,
    /// `MURU_MEDIA_DIR`: a file hint root by default.
    pub media: PathBuf,
    /// `MURU_UPLOADS_DIR`: never served.
    pub uploads: PathBuf,
}

impl DataDirs {
    /// The parts of `data`: a relative `media` or `uploads` is taken from
    /// the data directory, and each defaults to its name there.
    pub fn new(data: PathBuf, media: Option<&str>, uploads: Option<&str>) -> Self {
        let part = |given: Option<&str>, default: &str| {
            let given = Path::new(given.filter(|text| !text.is_empty()).unwrap_or(default));

            if given.is_absolute() {
                given.to_path_buf()
            } else {
                data.join(given)
            }
        };

        Self {
            media: part(media, MEDIA_PART),
            uploads: part(uploads, UPLOADS_PART),
            data,
        }
    }

    /// The three variables, in the order the table of the guide gives
    /// them.
    pub fn variables(&self) -> Vec<(String, String)> {
        vec![
            (DATA_VARIABLE.to_owned(), self.data.display().to_string()),
            (MEDIA_VARIABLE.to_owned(), self.media.display().to_string()),
            (
                UPLOADS_VARIABLE.to_owned(),
                self.uploads.display().to_string(),
            ),
        ]
    }

    /// Each part with its name, data first.
    pub fn parts(&self) -> [(&'static str, &Path); 3] {
        [
            ("data", &self.data),
            ("media", &self.media),
            ("uploads", &self.uploads),
        ]
    }

    /// Check the layout: the media part, the one served, may contain
    /// neither the data directory nor the uploads part, and no two parts
    /// are one directory. Checked on the paths as given and as they
    /// resolve through symbolic links.
    pub fn check(&self) -> Result<(), String> {
        for dirs in [self.clone(), self.resolved()] {
            if dirs.media == dirs.data || dirs.media == dirs.uploads || dirs.data == dirs.uploads {
                return Err(format!(
                    "the data directory {}, its media part {} and its uploads part {} must be \
                     three directories",
                    self.data.display(),
                    self.media.display(),
                    self.uploads.display()
                ));
            }

            if within(&dirs.data, &dirs.media) {
                return Err(format!(
                    "the media part {} contains the data directory {}, which is never served \
                     (see {FILE_HINTS_GUIDE})",
                    self.media.display(),
                    self.data.display()
                ));
            }

            if within(&dirs.uploads, &dirs.media) {
                return Err(format!(
                    "the media part {} contains the uploads part {}, which is never served \
                     (see {FILE_HINTS_GUIDE})",
                    self.media.display(),
                    self.uploads.display()
                ));
            }
        }

        Ok(())
    }

    /// The parts as they resolve through symbolic links, as far as they
    /// exist.
    pub fn resolved(&self) -> Self {
        Self {
            data: resolve(&self.data),
            media: resolve(&self.media),
            uploads: resolve(&self.uploads),
        }
    }
}

/// What a directory in configuration names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// A directory by its path: absolute, or relative to the source.
    Path(&'a str),
    /// `media:` or `media:SUBDIR`: the media part, or a directory in it.
    Media(&'a str),
    /// `static:` or `static:SUBDIR`: the release's directory of built
    /// static files, or a directory in it.
    Static(&'a str),
    /// `source:` or `source:SUBDIR`: the release's source directory, or a
    /// directory in it (issue 900), which a relative path names too.
    Source(&'a str),
    /// `data:` or `data:SUBDIR`: the data directory, or a directory in
    /// it. Never served, so only [`Place::parse_any`] reads it, for a
    /// named place's definition and an `env` value.
    Data(&'a str),
    /// `uploads:` or `uploads:SUBDIR`: the uploads part, likewise.
    Uploads(&'a str),
    /// `NAME:` or `NAME:SUBDIR`: a named place (issue 1030), or a
    /// directory in it.
    Named(&'a str, &'a str),
}

/// The places a release is given, for resolving a [`Place`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Provided<'a> {
    /// The application's data directory, when it has one.
    pub data: Option<&'a DataDirs>,
    /// The release's directory of built static files, when it has one.
    pub static_dir: Option<&'a Path>,
    /// The named places, resolved (issue 1030), when there are any.
    pub named: Option<&'a BTreeMap<String, Named>>,
}

/// What an absolute path is told where a place or a directory in the
/// source belongs (issue 1030's rule 3).
fn absolute_refused(text: &str) -> String {
    format!(
        "{text:?} is an absolute path; declare a place in [tool.muru.places] and bind it where \
         the project runs"
    )
}

impl<'a> Place<'a> {
    /// Read a directory a release serves, as configuration writes it:
    /// a file hint root or a static entry's directory. `data:` and
    /// `uploads:` are refused, saying why; any other lower-case
    /// identifier followed by a colon is a named place (issue 1030), and
    /// any other text is a path, so a directory whose name starts with
    /// `media:` is written `./media:x`. A relative path stays a path,
    /// though it names a directory in the source as `source:` does: see
    /// [`Place::in_source`]. Like what follows `source:`, it may not
    /// leave the source with `..` (issue 1027), and an absolute path is
    /// refused, since a place's binding gives one (issue 1030).
    pub fn parse(text: &'a str) -> Result<Self, String> {
        Self::parse_in(text, None)
    }

    /// [`Place::parse`] where the release's source is known, so that the
    /// refusal of a relative path that leaves it names the directory the
    /// path was taken from.
    pub fn parse_in(text: &'a str, source: Option<&Path>) -> Result<Self, String> {
        match Self::parse_any(text, source)? {
            Self::Data(_) => Err(format!(
                "{text:?}: the data directory is never served; keep files to serve in media: \
                 (see {FILE_HINTS_GUIDE})"
            )),
            Self::Uploads(_) => Err(format!(
                "{text:?}: the uploads part holds files kept but never served; save files to \
                 serve in media: (see {FILE_HINTS_GUIDE})"
            )),
            place => Ok(place),
        }
    }

    /// Read a directory that is given to the application rather than
    /// served, a named place's default or an `env` value: as
    /// [`Place::parse_in`], with `data:` and `uploads:` allowed.
    pub fn parse_any(text: &'a str, source: Option<&Path>) -> Result<Self, String> {
        let Some((name, rest)) = reference(text) else {
            // A release's directories stay in its source, so that a canary
            // or a rollback serves its own files and the path means the
            // same however the release runs: `..` is refused, never
            // resolved, and an absolute path belongs in a binding.

            let path = Path::new(text);

            if path.is_absolute() {
                return Err(absolute_refused(text));
            }

            let leaves = path
                .components()
                .any(|component| matches!(component, Component::ParentDir));

            if leaves {
                let base = source
                    .map(|source| format!(" ({})", source.display()))
                    .unwrap_or_default();

                return Err(format!(
                    "{text:?} leaves the release's source{base}; name a directory in it, use \
                     media:SUBDIR for files every release shares, or declare a place in \
                     [tool.muru.places] and bind it where the project runs"
                ));
            }

            return Ok(Self::Path(text));
        };

        let climbs = Path::new(rest)
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir));

        if climbs {
            return Err(format!(
                "{text:?}: what follows the prefix is a directory inside it, with no .. and \
                 not absolute"
            ));
        }

        Ok(match name {
            "media" => Self::Media(rest),
            "static" => Self::Static(rest),
            "source" => Self::Source(rest),
            "data" => Self::Data(rest),
            "uploads" => Self::Uploads(rest),
            "header" | "unix" => {
                return Err(format!("{text:?}: {name}: does not name a directory"));
            }
            name => Self::Named(name, rest),
        })
    }

    /// The named place this refers to, if it is one.
    pub fn named(self) -> Option<&'a str> {
        match self {
            Self::Named(name, _) => Some(name),
            _ => None,
        }
    }

    /// Whether the place is one Muru provides rather than a path.
    pub fn is_provided(self) -> bool {
        matches!(self, Self::Media(_) | Self::Static(_))
    }

    /// The directory in the source a place names, by its path relative to
    /// the source: `source:SUBDIR`'s, or a relative path's, which means
    /// the same (issue 900). None for an absolute path or a place Muru
    /// provides.
    pub fn in_source(self) -> Option<&'a str> {
        match self {
            Self::Source(rest) => Some(rest),
            Self::Path(text) if !Path::new(text).is_absolute() => Some(text),
            _ => None,
        }
    }

    /// The directory, absolute: a relative path is taken from `source`;
    /// a provided place from what `provided` holds, or why it cannot
    /// be; a named place from those `provided` has resolved.
    pub fn resolve(self, source: &Path, provided: &Provided<'_>) -> Result<PathBuf, String> {
        self.resolve_base(source, provided).map(|(path, _)| path)
    }

    /// [`Place::resolve`], with the place Muru provides that the
    /// directory lies in, which a named place takes from what it refers
    /// to.
    pub fn resolve_base(
        self,
        source: &Path,
        provided: &Provided<'_>,
    ) -> Result<(PathBuf, Base), String> {
        let no_data = |what: &str| {
            format!(
                "{what} and it has no data directory here; under muructl serve, name one with \
                 --data-dir"
            )
        };

        match self {
            Self::Path(text) if Path::new(text).is_absolute() => {
                Ok((PathBuf::from(text), Base::Path))
            }
            Self::Path(text) => Ok((source.join(text), Base::Source)),
            Self::Source(rest) => Ok((under(source, rest), Base::Source)),
            Self::Data(rest) => provided
                .data
                .map(|dirs| (under(&dirs.data, rest), Base::Data))
                .ok_or_else(|| no_data("data: names the application's data directory,")),
            Self::Uploads(rest) => provided
                .data
                .map(|dirs| (under(&dirs.uploads, rest), Base::Uploads))
                .ok_or_else(|| no_data("uploads: names the application's uploads part,")),
            Self::Named(name, rest) => {
                let named = provided.named.and_then(|named| named.get(name));

                match named {
                    Some(place) => Ok((under(&place.path, rest), place.base)),
                    None => Err(undefined(
                        name,
                        provided
                            .named
                            .into_iter()
                            .flat_map(|named| named.keys().map(String::as_str)),
                    )),
                }
            }
            Self::Media(rest) => provided
                .data
                .map(|dirs| (under(&dirs.media, rest), Base::Media))
                .ok_or_else(|| {
                    "media: names the application's media part, and it has no data directory \
                     here; under muructl serve, name one with --data-dir"
                        .to_owned()
                }),
            Self::Static(rest) => provided
                .static_dir
                .map(|dir| (under(dir, rest), Base::Static))
                .ok_or_else(|| {
                    "static: names the release's directory of built static files, which it \
                     does not have here"
                        .to_owned()
                }),
        }
    }
}

/// A directory inside `base`, or `base` itself when `rest` is empty.
fn under(base: &Path, rest: &str) -> PathBuf {
    if rest.is_empty() {
        base.to_path_buf()
    } else {
        base.join(rest)
    }
}

/// Which place Muru provides a directory lies in, by how configuration
/// reached it: through a prefix, or through the named places that refer
/// to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    /// None: an absolute path a binding gave.
    Path,
    /// The release's source.
    Source,
    /// The media part, the one part ever served.
    Media,
    /// The release's directory of built static files.
    Static,
    /// The data directory, never served.
    Data,
    /// The uploads part, never served.
    Uploads,
}

/// Whether Muru makes a named place's directory when it is missing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Create {
    /// Nothing is made, and a missing directory stops the start.
    #[default]
    No,
    /// The directory alone is made; its parent must exist.
    Dir,
    /// The directory and every missing directory above it are made.
    Parents,
}

/// A place a project declares, an entry of `[tool.muru.places]`: its
/// default as a string, or a table, where `{}` declares a place with no
/// default, which every way of running must bind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Declaration {
    /// The default: a place reference such as `media:reports`, or a
    /// relative path in the source.
    Default(String),
    /// The table form.
    Table(DeclarationTable),
}

/// The table form of a place's declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeclarationTable {
    /// The default: a place reference such as `media:reports`, or a
    /// relative path in the source. With none, the place must be bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Whether the directory is made when it is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "no"))]
    pub create: Option<Create>,
    /// The permissions of each directory that is made, as an octal
    /// number such as 0o750.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "what the umask leaves"))]
    pub mode: Option<u32>,
}

impl Declaration {
    /// The default, when there is one.
    pub fn default(&self) -> Option<&str> {
        match self {
            Self::Default(text) => Some(text),
            Self::Table(table) => table.default.as_deref(),
        }
    }

    /// Whether the directory is made, when the declaration says.
    pub fn create(&self) -> Option<Create> {
        match self {
            Self::Default(_) => None,
            Self::Table(table) => table.create,
        }
    }

    /// The mode a made directory is given, when the declaration says.
    pub fn mode(&self) -> Option<u32> {
        match self {
            Self::Default(_) => None,
            Self::Table(table) => table.mode,
        }
    }
}

/// Where a place is in one way of running, an entry of a `[places]`
/// table of bindings: the directory as a string, or a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Binding {
    /// The directory: an absolute path, a relative path, or a place
    /// reference such as `media:reports`.
    Path(String),
    /// The table form.
    Table(BindingTable),
}

/// The table form of a place's binding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BindingTable {
    /// The directory: an absolute path, a relative path, or a place
    /// reference such as `media:reports`.
    pub path: String,
    /// Whether the directory is made when it is missing, in place of
    /// what the declaration says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<Create>,
    /// The permissions of each directory that is made, as an octal
    /// number such as 0o750, in place of what the declaration says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

impl Binding {
    /// The directory as written.
    pub fn path(&self) -> &str {
        match self {
            Self::Path(text) => text,
            Self::Table(table) => &table.path,
        }
    }

    /// The binding with another directory, its other keys kept.
    pub fn with_path(&self, path: String) -> Self {
        match self {
            Self::Path(_) => Self::Path(path),
            Self::Table(table) => Self::Table(BindingTable {
                path,
                ..table.clone()
            }),
        }
    }

    fn create(&self) -> Option<Create> {
        match self {
            Self::Path(_) => None,
            Self::Table(table) => table.create,
        }
    }

    fn mode(&self) -> Option<u32> {
        match self {
            Self::Path(_) => None,
            Self::Table(table) => table.mode,
        }
    }
}

/// Check the places a project declares: each name, each default a place
/// reference or a relative path in the source and never an absolute
/// path, and each mode a set of permission bits.
pub fn check_declarations(declared: &BTreeMap<String, Declaration>) -> Result<(), String> {
    for (name, declaration) in declared {
        check_place_name(name)?;

        if let Some(default) = declaration.default() {
            if default.is_empty() {
                return Err(format!(
                    "place {name}: the default names no directory; write {name} = {{}} for a \
                     place with no default"
                ));
            }

            Place::parse_any(default, None).map_err(|error| format!("place {name}: {error}"))?;
        }

        check_mode(name, declaration.mode())?;
    }

    Ok(())
}

fn check_mode(name: &str, mode: Option<u32>) -> Result<(), String> {
    match mode {
        Some(mode) if mode > 0o7777 => Err(format!(
            "place {name}: mode {mode:#o} is not a set of permissions, an octal number such \
             as 0o750"
        )),
        _ => Ok(()),
    }
}

/// A place as one way of running has bound it, its directory absolute or
/// a place reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    /// The directory: an absolute path or a place reference.
    pub value: String,
    /// Whether the directory is made, when a binding says.
    pub create: Option<Create>,
    /// The mode a made directory is given, when a binding says.
    pub mode: Option<u32>,
    /// Where the binding was written, for a message.
    pub origin: String,
}

/// The bindings of one way of running, by place, each layer laid over
/// the ones before it.
pub type Bindings = BTreeMap<String, Bound>;

/// How a layer of bindings reads a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paths {
    /// Absolute paths, and relative ones taken from the layer's base,
    /// which may leave it: a machine's own file or a command line.
    Any,
    /// Relative paths in the layer's base alone, with no `..`: a table
    /// committed with the project.
    InProject,
}

/// Lay a table of bindings over `into`: each name is checked, a relative
/// path is taken from `base`, a place reference is kept as it is, and a
/// later layer's directory replaces an earlier one's, as do its `create`
/// and `mode` where it gives them. `origin` says where the table was
/// written.
pub fn bind(
    into: &mut Bindings,
    table: &BTreeMap<String, Binding>,
    base: &Path,
    origin: &str,
    paths: Paths,
) -> Result<(), String> {
    for (name, binding) in table {
        let refused = |error: String| format!("{origin}: {error}");
        check_place_name(name).map_err(refused)?;
        check_mode(name, binding.mode()).map_err(refused)?;
        let text = binding.path();

        if text.is_empty() {
            return Err(refused(format!(
                "place {name}: the binding names no directory"
            )));
        }

        let value = if reference(text).is_some() {
            Place::parse_any(text, None)
                .map_err(|error| refused(format!("place {name}: {error}")))?;
            text.to_owned()
        } else if paths == Paths::InProject {
            // A committed table is shared by every checkout, so it names
            // a directory in the project and no machine's path.

            Place::parse_any(text, Some(base))
                .map_err(|error| refused(format!("place {name}: {error}")))?;
            normal(&base.join(text)).display().to_string()
        } else {
            normal(&base.join(text)).display().to_string()
        };

        let earlier = into.get(name);

        let bound = Bound {
            value,
            create: binding
                .create()
                .or(earlier.and_then(|earlier| earlier.create)),
            mode: binding.mode().or(earlier.and_then(|earlier| earlier.mode)),
            origin: origin.to_owned(),
        };
        into.insert(name.clone(), bound);
    }

    Ok(())
}

/// A named place, resolved for one release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// Its directory, absolute.
    pub path: PathBuf,
    /// Whether the directory is made when it is missing.
    pub create: Create,
    /// The mode a made directory is given.
    pub mode: Option<u32>,
    /// The place Muru provides it lies in, through what it refers to.
    pub base: Base,
}

/// What the named places of one release are resolved from.
#[derive(Debug, Clone, Copy)]
pub struct Sources<'a> {
    /// The places the project declares.
    pub declared: &'a BTreeMap<String, Declaration>,
    /// The bindings of this way of running, which replace the defaults.
    pub bound: &'a Bindings,
    /// The daemon's machine-wide places: each is the release's only
    /// when a declaration, a binding or a setting of the release reaches
    /// it. None anywhere else.
    pub shared: Option<&'a Bindings>,
    /// The places the release's settings refer to, each with the
    /// setting that does, for a message: `("sendfile_roots", "reports")`.
    pub used: &'a [(String, String)],
    /// Whether a bound place that nothing declares or uses is refused,
    /// as it is where one release is all there is.
    pub refuse_unused: bool,
}

/// The place a setting refers to by name, if it refers to one: the name
/// before the colon of a reference that is not to a place Muru provides.
pub fn used_name(text: &str) -> Option<&str> {
    reference(text)
        .map(|(name, _)| name)
        .filter(|name| !RESERVED_NAMES.contains(name))
}

/// The place an `env` value's `place` names, which may be written with
/// or without the colon, if it is not one Muru provides.
pub fn env_place_name(text: &str) -> Option<&str> {
    let name = text.split_once(':').map_or(text, |(name, _)| name);
    (identifier(name) && !RESERVED_NAMES.contains(&name)).then_some(name)
}

/// An `env` value's `place` as a reference with its colon, so `models`
/// and `models:` are one.
pub fn env_place_reference(text: &str) -> String {
    if text.contains(':') {
        text.to_owned()
    } else {
        format!("{text}:")
    }
}

/// Resolve the named places of one release (issue 1030): bindings
/// replace defaults, then each place resolves what it refers to, in any
/// order, to an absolute path. Refused, saying which place and why: a
/// place with neither default nor binding (`how` says where to bind it,
/// given its name), a reference to a place that is not there, a cycle,
/// a place Muru provides that the release does not have and, when
/// `refuse_unused` asks, a bound place that nothing declares or uses.
pub fn resolve_named(
    sources: &Sources<'_>,
    source: &Path,
    provided: &Provided<'_>,
    how: &dyn Fn(&str) -> String,
) -> Result<BTreeMap<String, Named>, String> {
    check_declarations(sources.declared)?;

    let mut resolver = Resolver {
        sources,
        source,
        provided,
        how,
        resolved: BTreeMap::new(),
        chain: Vec::new(),
    };

    // A setting that refers to a place nobody defined is said first, by
    // the setting, since that is what the reader wrote.

    for (setting, name) in sources.used {
        if !resolver.defined(name) {
            return Err(format!(
                "{setting}: {}",
                undefined(name, resolver.names().iter().map(String::as_str))
            ));
        }
    }

    let own: BTreeSet<&String> = sources
        .declared
        .keys()
        .chain(sources.bound.keys())
        .chain(sources.used.iter().map(|(_, name)| name))
        .collect();

    for name in own {
        resolver.place(name)?;
    }

    if sources.refuse_unused {
        let used: BTreeSet<&str> = sources
            .used
            .iter()
            .map(|(_, name)| name.as_str())
            .chain(resolver.referred())
            .collect();

        for name in sources.bound.keys() {
            if !sources.declared.contains_key(name) && !used.contains(name.as_str()) {
                return Err(unused(name, sources.declared.keys().map(String::as_str)));
            }
        }
    }

    Ok(resolver.resolved)
}

/// What a bound place that nothing declares or uses is told, with the
/// closest declared name.
pub fn unused<'a>(name: &str, declared: impl Iterator<Item = &'a str>) -> String {
    let hint = closest(name, declared)
        .map(|close| format!("; did you mean {close:?}?"))
        .unwrap_or_default();

    format!("place {name:?} is bound but nothing declares or uses it{hint}")
}

/// What a reference to a place that is not there is told, with the
/// closest name there is.
fn undefined<'a>(name: &str, names: impl Iterator<Item = &'a str>) -> String {
    match closest(name, names) {
        Some(close) => format!("place {name:?} is not declared; did you mean {close:?}?"),
        None => format!(
            "place {name:?} is not declared; declare it in [tool.muru.places], or bind it where \
             the project runs"
        ),
    }
}

struct Resolver<'a> {
    sources: &'a Sources<'a>,
    source: &'a Path,
    provided: &'a Provided<'a>,
    how: &'a dyn Fn(&str) -> String,
    resolved: BTreeMap<String, Named>,
    chain: Vec<String>,
}

impl Resolver<'_> {
    /// Whether anything defines the place: a declaration, a binding or a
    /// machine-wide place.
    fn defined(&self, name: &str) -> bool {
        self.sources.declared.contains_key(name)
            || self.sources.bound.contains_key(name)
            || self
                .sources
                .shared
                .is_some_and(|shared| shared.contains_key(name))
    }

    /// Every name that is defined.
    fn names(&self) -> BTreeSet<String> {
        self.sources
            .declared
            .keys()
            .chain(self.sources.bound.keys())
            .chain(self.sources.shared.into_iter().flat_map(BTreeMap::keys))
            .cloned()
            .collect()
    }

    /// The places the definitions in force refer to.
    fn referred(&self) -> Vec<&str> {
        self.resolved
            .keys()
            .filter_map(|name| self.definition(name))
            .filter_map(|(value, _, _)| used_name(value))
            .collect()
    }

    /// What defines a place: the value in force, a reference, a path in
    /// the source or an absolute path, with whether its directory is
    /// made and the mode.
    fn definition(&self, name: &str) -> Option<(&str, Create, Option<u32>)> {
        let declared = self.sources.declared.get(name);
        let shared = self.sources.shared.and_then(|shared| shared.get(name));
        let bound = self.sources.bound.get(name).or(shared);

        let value = bound
            .map(|bound| bound.value.as_str())
            .or_else(|| declared.and_then(Declaration::default))?;
        let create = bound
            .and_then(|bound| bound.create)
            .or_else(|| declared.and_then(Declaration::create))
            .unwrap_or_default();
        let mode = bound
            .and_then(|bound| bound.mode)
            .or_else(|| declared.and_then(Declaration::mode));

        Some((value, create, mode))
    }

    /// Resolve one place, and those it refers to first.
    fn place(&mut self, name: &str) -> Result<(PathBuf, Base), String> {
        if let Some(place) = self.resolved.get(name) {
            return Ok((place.path.clone(), place.base));
        }

        if let Some(at) = self.chain.iter().position(|link| link == name) {
            let mut chain = self.chain[at..].to_vec();
            chain.push(name.to_owned());

            return Err(format!(
                "place {name} refers to itself: {}",
                chain.join(" -> ")
            ));
        }

        if !self.defined(name) {
            return Err(undefined(name, self.names().iter().map(String::as_str)));
        }

        let Some((value, create, mode)) = self.definition(name) else {
            return Err(format!(
                "place {name} has no directory: bind it with {}",
                (self.how)(name)
            ));
        };
        let value = value.to_owned();
        let refused = |error: String| format!("place {name}: {error}");

        let (path, base) = if Path::new(&value).is_absolute() {
            (PathBuf::from(&value), Base::Path)
        } else {
            match Place::parse_any(&value, Some(self.source)).map_err(refused)? {
                Place::Named(other, rest) => {
                    self.chain.push(name.to_owned());
                    let found = self.place(other);
                    self.chain.pop();

                    // A cycle is said once, by the chain, and anything
                    // else by the place that refers to it.

                    let (base_path, base) = found.map_err(|error| {
                        if error.contains(" refers to itself: ") {
                            error
                        } else {
                            refused(error)
                        }
                    })?;

                    (under(&base_path, rest), base)
                }
                place => place
                    .resolve_base(self.source, self.provided)
                    .map_err(refused)?,
            }
        };

        self.resolved.insert(
            name.to_owned(),
            Named {
                path: path.clone(),
                create,
                mode,
                base,
            },
        );

        Ok((path, base))
    }
}

/// The name closest to `name` among `names`, when one is close enough
/// to be what was meant: within two edits, and at most half the name.
pub fn closest<'a>(name: &str, names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    names
        .filter(|candidate| *candidate != name)
        .map(|candidate| (edits(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= 2 && *distance * 2 <= name.len())
        .min()
        .map(|(_, candidate)| candidate)
}

/// The edit distance between two names: insertions, deletions and
/// substitutions.
fn edits(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();

    for (i, a) in left.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;

        for (j, b) in right.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(a != *b))
                .min(above + 1)
                .min(row[j] + 1);
            diagonal = above;
        }
    }

    row[right.len()]
}

/// Check a directory that would be served, by a static entry or as a
/// file hint root, against the application's data directory: the data
/// directory, anything in it but the media part, the uploads part and
/// any directory containing either is refused. Checked on the paths as
/// given and as they resolve through symbolic links.
pub fn check_served(what: &str, path: &Path, dirs: &DataDirs) -> Result<(), String> {
    let given = (normal(path), normal_dirs(dirs));
    let resolved = (resolve(path), dirs.resolved());

    for (path, dirs) in [&given, &resolved] {
        let refusal = if path == &dirs.data {
            Some("is the data directory")
        } else if path == &dirs.uploads {
            Some("is the uploads part")
        } else if within(&dirs.data, path) {
            Some("contains the data directory")
        } else if within(&dirs.uploads, path) {
            Some("contains the uploads part")
        } else if within(path, &dirs.uploads) {
            Some("is in the uploads part")
        } else if within(path, &dirs.data) && !within(path, &dirs.media) {
            Some("is in the data directory outside its media part")
        } else {
            None
        };

        if let Some(refusal) = refusal {
            return Err(format!(
                "{what}: {} {refusal}, which is never served; only the media part is (see \
                 {FILE_HINTS_GUIDE})",
                given.0.display()
            ));
        }
    }

    Ok(())
}

/// Whether `inner` is `outer` or lies beneath it, by components.
fn within(inner: &Path, outer: &Path) -> bool {
    inner.starts_with(outer)
}

fn normal_dirs(dirs: &DataDirs) -> DataDirs {
    DataDirs {
        data: normal(&dirs.data),
        media: normal(&dirs.media),
        uploads: normal(&dirs.uploads),
    }
}

/// A path with `.` removed and `..` taken back a component, without
/// looking at the file system.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();

    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }

    out
}

/// A path resolved through symbolic links as far as it exists, the rest
/// added as written.
pub fn resolve(path: &Path) -> PathBuf {
    let path = normal(path);
    let mut existing = path.as_path();
    let mut rest = Vec::new();

    loop {
        if let Ok(resolved) = std::fs::canonicalize(existing) {
            let mut resolved = resolved;

            for name in rest.iter().rev() {
                resolved.push(name);
            }

            return resolved;
        }

        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path,
        }
    }
}

/// The directory `muructl run` keeps an application's places in, under
/// the user state location: `runs/NAME-HASH`, the hash from the
/// project's resolved path, so two checkouts of one project do not
/// share a database. `hash` is the hex digest of that path.
pub fn run_places(user_state: &Path, name: &str, hash: &str) -> PathBuf {
    let short = &hash[..hash.len().min(12)];
    user_state.join("runs").join(format!("{name}-{short}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> DataDirs {
        DataDirs::new(PathBuf::from("/srv/state/data/shop"), None, None)
    }

    #[test]
    fn the_parts_default_to_their_names_and_relative_ones_are_taken_from_the_data_directory() {
        let dirs = dirs();
        assert_eq!(dirs.media, Path::new("/srv/state/data/shop/media"));
        assert_eq!(dirs.uploads, Path::new("/srv/state/data/shop/uploads"));

        let moved = DataDirs::new(PathBuf::from("/srv/shop"), Some("/mnt/media"), Some("in"));
        assert_eq!(moved.media, Path::new("/mnt/media"));
        assert_eq!(moved.uploads, Path::new("/srv/shop/in"));
        assert_eq!(
            moved.variables(),
            [
                ("MURU_DATA_DIR".to_owned(), "/srv/shop".to_owned()),
                ("MURU_MEDIA_DIR".to_owned(), "/mnt/media".to_owned()),
                ("MURU_UPLOADS_DIR".to_owned(), "/srv/shop/in".to_owned()),
            ]
        );
        assert!(moved.check().is_ok());
    }

    #[test]
    fn a_media_part_containing_the_data_directory_or_uploads_is_refused() {
        let around = DataDirs::new(PathBuf::from("/srv/shop/data"), Some("/srv/shop"), None);
        assert!(
            around
                .check()
                .unwrap_err()
                .contains("contains the data directory")
        );

        let uploads = DataDirs::new(PathBuf::from("/srv/shop"), None, Some("media/in"));
        assert!(
            uploads
                .check()
                .unwrap_err()
                .contains("contains the uploads part")
        );

        let same = DataDirs::new(PathBuf::from("/srv/shop"), Some("files"), Some("files"));
        assert!(same.check().unwrap_err().contains("three directories"));
    }

    #[test]
    fn places_are_read_from_their_prefixes_and_data_and_uploads_are_refused() {
        assert_eq!(Place::parse("media:"), Ok(Place::Media("")));
        assert_eq!(Place::parse("media:public"), Ok(Place::Media("public")));
        assert_eq!(Place::parse("static:"), Ok(Place::Static("")));
        assert_eq!(Place::parse("static:admin"), Ok(Place::Static("admin")));
        assert_eq!(Place::parse("./media:x"), Ok(Place::Path("./media:x")));
        assert_eq!(Place::parse("source:"), Ok(Place::Source("")));
        assert_eq!(Place::parse("source:assets"), Ok(Place::Source("assets")));
        assert!(Place::parse("source:../other").is_err());
        assert_eq!(
            Place::parse("source:assets").unwrap().in_source(),
            Some("assets")
        );
        assert_eq!(Place::parse("assets").unwrap().in_source(), Some("assets"));
        assert_eq!(Place::parse("media:").unwrap().in_source(), None);
        assert_eq!(
            Place::parse("source:assets")
                .unwrap()
                .resolve(Path::new("/srv/shop"), &Provided::default()),
            Ok(PathBuf::from("/srv/shop/assets"))
        );
        assert_eq!(Place::parse("shop/static"), Ok(Place::Path("shop/static")));
        assert!(Place::parse("data:").unwrap_err().contains("never served"));
        assert!(
            Place::parse("uploads:x")
                .unwrap_err()
                .contains("never served")
        );
        assert!(Place::parse("media:../x").unwrap_err().contains("no .."));
        assert!(Place::parse("media:/etc").unwrap_err().contains("no .."));
    }

    #[test]
    fn a_relative_path_that_leaves_the_source_is_refused_naming_what_to_write() {
        // Issue 1027: with no prefix as after source:, and never resolved.

        for text in ["../reports", "a/../../reports", "reports/.."] {
            let refused = Place::parse(text).unwrap_err();
            assert!(
                refused.starts_with(&format!("{text:?} leaves the release's source; ")),
                "{refused}"
            );
        }

        assert_eq!(
            Place::parse_in("../reports", Some(Path::new("/srv/site/app"))).unwrap_err(),
            "\"../reports\" leaves the release's source (/srv/site/app); name a directory in \
             it, use media:SUBDIR for files every release shares, or declare a place in \
             [tool.muru.places] and bind it where the project runs"
        );

        // A name with dots in it is a name.

        assert_eq!(Place::parse("..reports"), Ok(Place::Path("..reports")));
        assert_eq!(Place::parse("./reports"), Ok(Place::Path("./reports")));
    }

    #[test]
    fn a_place_resolves_to_its_directory_or_says_why_it_has_none() {
        let dirs = dirs();
        let static_dir = PathBuf::from("/srv/state/static/shop/r1");
        let provided = Provided {
            data: Some(&dirs),
            static_dir: Some(&static_dir),
            named: None,
        };
        let source = Path::new("/src/shop");
        let resolve = |text: &str, provided: &Provided<'_>| {
            Place::parse(text).unwrap().resolve(source, provided)
        };

        assert_eq!(
            resolve("media:public", &provided).unwrap(),
            Path::new("/srv/state/data/shop/media/public")
        );
        assert_eq!(resolve("static:", &provided).unwrap(), static_dir);
        assert_eq!(
            resolve("assets", &provided).unwrap(),
            Path::new("/src/shop/assets")
        );
        let none = Provided::default();
        assert!(resolve("media:", &none).unwrap_err().contains("--data-dir"));
        assert!(resolve("static:", &none).is_err());
    }

    #[test]
    fn only_media_is_served() {
        let dirs = dirs();
        let check = |path: &str| check_served("static /files/", Path::new(path), &dirs);

        assert!(check("/srv/state/data/shop/media").is_ok());
        assert!(check("/srv/state/data/shop/media/public").is_ok());
        assert!(check("/srv/other").is_ok());

        for (path, why) in [
            ("/srv/state/data/shop", "is the data directory"),
            ("/srv/state", "contains the data directory"),
            ("/srv/state/data/shop/uploads", "is the uploads part"),
            ("/srv/state/data/shop/uploads/x", "is in the uploads part"),
            ("/srv/state/data/shop/cache", "outside its media part"),
            ("/srv/state/data/shop/media/../db", "outside its media part"),
        ] {
            let refused = check(path).unwrap_err();
            assert!(refused.contains(why), "{path}: {refused}");
            assert!(refused.contains(FILE_HINTS_GUIDE), "{refused}");
        }

        let uploads_apart = DataDirs::new(PathBuf::from("/srv/shop"), None, Some("/srv/in"));
        assert!(
            check_served("root", Path::new("/srv"), &uploads_apart)
                .unwrap_err()
                .contains("contains the data directory")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_leads_into_the_data_directory_through_a_link_is_refused() {
        let base = std::env::temp_dir().join(format!("muru-places-{}", std::process::id()));
        let data = base.join("data");
        std::fs::create_dir_all(data.join("media")).unwrap();
        std::os::unix::fs::symlink(&data, base.join("link")).unwrap();
        let dirs = DataDirs::new(data.clone(), None, None);

        let refused = check_served("root", &base.join("link"), &dirs).unwrap_err();
        assert!(refused.contains("is the data directory"), "{refused}");
        assert!(check_served("root", &base.join("link/media"), &dirs).is_ok());

        // A media part moved behind a link to the uploads part is refused.

        std::fs::remove_dir(data.join("media")).unwrap();
        std::fs::create_dir_all(data.join("uploads")).unwrap();
        std::os::unix::fs::symlink(data.join("uploads"), data.join("media")).unwrap();
        assert!(dirs.check().is_err());

        std::fs::remove_dir_all(&base).unwrap();
    }

    fn declared(entries: &[(&str, &str)]) -> BTreeMap<String, Declaration> {
        entries
            .iter()
            .map(|(name, text)| {
                let table: BTreeMap<String, Declaration> =
                    toml::from_str(&format!("{name} = {text}")).unwrap();
                table.into_iter().next().unwrap()
            })
            .collect()
    }

    fn bindings(text: &str) -> BTreeMap<String, Binding> {
        toml::from_str(text).unwrap()
    }

    fn how(name: &str) -> String {
        format!("--place {name}=DIR")
    }

    #[test]
    fn a_reference_is_a_lower_case_name_and_a_colon_and_an_absolute_path_is_refused() {
        // Issue 1030: any identifier followed by a colon names a place.

        assert_eq!(Place::parse("reports:"), Ok(Place::Named("reports", "")));
        assert_eq!(
            Place::parse("data_sets2:public/x"),
            Ok(Place::Named("data_sets2", "public/x"))
        );
        assert_eq!(Place::parse("./reports:x"), Ok(Place::Path("./reports:x")));
        assert_eq!(Place::parse("Reports:x"), Ok(Place::Path("Reports:x")));
        assert!(Place::parse("reports:../x").unwrap_err().contains("no .."));
        assert!(Place::parse("header:x").is_err());

        // Served directories refuse data: and uploads:, a definition and
        // an env value take them.

        assert_eq!(
            Place::parse_any("data:models", None),
            Ok(Place::Data("models"))
        );
        assert_eq!(Place::parse_any("uploads:", None), Ok(Place::Uploads("")));

        // Rule 3.

        assert_eq!(
            Place::parse("/srv/shop/reports").unwrap_err(),
            "\"/srv/shop/reports\" is an absolute path; declare a place in [tool.muru.places] \
             and bind it where the project runs"
        );

        assert!(check_place_name("data_sets2").is_ok());

        for name in ["Reports", "2x", "a-b", "", "media", "unix"] {
            assert!(check_place_name(name).is_err(), "{name}");
        }

        assert_eq!(place_variable("data_sets"), "MURU_PLACE_DATA_SETS");
        assert!(is_variable("MURU_PLACE_X") && is_variable("MURU_DATA_DIR"));
        assert!(!is_variable("MURU_APP"));
    }

    #[test]
    fn places_resolve_by_reference_in_any_order_with_bindings_over_defaults() {
        let dirs = dirs();
        let provided = Provided {
            data: Some(&dirs),
            ..Default::default()
        };
        let source = Path::new("/src/shop");
        let places = declared(&[
            ("archive", "'reports:archive'"),
            (
                "reports",
                "{ default = 'media:reports', create = 'dir', mode = 0o750 }",
            ),
            ("fixtures", "'tests/fixtures'"),
            ("models", "'data:models'"),
            ("datasets", "{}"),
        ]);
        let resolve = |bound: &Bindings| {
            resolve_named(
                &Sources {
                    declared: &places,
                    bound,
                    shared: None,
                    used: &[],
                    refuse_unused: true,
                },
                source,
                &provided,
                &how,
            )
        };

        // A place with no default must be bound, and the message says how.

        assert_eq!(
            resolve(&Bindings::new()).unwrap_err(),
            "place datasets has no directory: bind it with --place datasets=DIR"
        );

        let mut bound = Bindings::new();
        bind(
            &mut bound,
            &bindings("datasets = 'sample'"),
            Path::new("/checkout"),
            "[tool.muru.run.places]",
            Paths::InProject,
        )
        .unwrap();
        let named = resolve(&bound).unwrap();
        let path = |name: &str| named[name].path.display().to_string();

        assert_eq!(path("reports"), "/srv/state/data/shop/media/reports");
        assert_eq!(
            path("archive"),
            "/srv/state/data/shop/media/reports/archive"
        );
        assert_eq!(path("fixtures"), "/src/shop/tests/fixtures");
        assert_eq!(path("models"), "/srv/state/data/shop/models");
        assert_eq!(path("datasets"), "/checkout/sample");
        assert_eq!(named["archive"].base, Base::Media);
        assert_eq!(named["models"].base, Base::Data);
        assert_eq!(named["datasets"].base, Base::Path);
        assert_eq!(
            (named["reports"].create, named["reports"].mode),
            (Create::Dir, Some(0o750))
        );
        assert_eq!(named["archive"].create, Create::No);

        // A later layer replaces the directory and the keys it gives;
        // binding reports elsewhere moves archive with it.

        bind(
            &mut bound,
            &bindings("reports = { path = '/mnt/reports', create = 'parents' }\ndatasets = '../d'"),
            Path::new("/checkout/sub"),
            "--place",
            Paths::Any,
        )
        .unwrap();
        let named = resolve(&bound).unwrap();
        assert_eq!(named["archive"].path, Path::new("/mnt/reports/archive"));
        assert_eq!(named["archive"].base, Base::Path);
        assert_eq!(
            (named["reports"].create, named["reports"].mode),
            (Create::Parents, Some(0o750))
        );
        assert_eq!(named["datasets"].path, Path::new("/checkout/d"));
    }

    #[test]
    fn a_cycle_an_undefined_place_and_an_unused_binding_are_refused() {
        let source = Path::new("/src/shop");
        let provided = Provided::default();
        let resolve = |places: &BTreeMap<String, Declaration>,
                       bound: &Bindings,
                       used: &[(String, String)]| {
            resolve_named(
                &Sources {
                    declared: places,
                    bound,
                    shared: None,
                    used,
                    refuse_unused: true,
                },
                source,
                &provided,
                &how,
            )
        };
        let none = Bindings::new();

        let cycle = declared(&[("archive", "'reports:a'"), ("reports", "'archive:r'")]);
        assert_eq!(
            resolve(&cycle, &none, &[]).unwrap_err(),
            "place archive refers to itself: archive -> reports -> archive"
        );

        let misspelt = declared(&[("archive", "'reprots:a'"), ("reports", "'var/reports'")]);
        assert_eq!(
            resolve(&misspelt, &none, &[]).unwrap_err(),
            "place archive: place \"reprots\" is not declared; did you mean \"reports\"?"
        );

        let places = declared(&[("datasets", "'var/datasets'")]);
        let used = [("sendfile_roots".to_owned(), "models".to_owned())];
        assert!(
            resolve(&places, &none, &used)
                .unwrap_err()
                .starts_with("sendfile_roots: place \"models\" is not declared; declare it in")
        );

        // A place with no data directory to be in says so, by its name.

        let media = declared(&[("reports", "'media:reports'")]);
        assert!(
            resolve(&media, &none, &[])
                .unwrap_err()
                .starts_with("place reports: media: names the application's media part")
        );

        // A bound place nothing declares or uses is a misspelling; one a
        // setting or another place uses is the operator's own.

        let mut bound = Bindings::new();
        bind(
            &mut bound,
            &bindings("dataset = '/srv/d'"),
            Path::new("/"),
            "[places]",
            Paths::Any,
        )
        .unwrap();
        assert_eq!(
            resolve(&places, &bound, &[]).unwrap_err(),
            "place \"dataset\" is bound but nothing declares or uses it; did you mean \
             \"datasets\"?"
        );

        let used = [("static /d/".to_owned(), "dataset".to_owned())];
        assert_eq!(
            resolve(&places, &bound, &used).unwrap()["dataset"].path,
            Path::new("/srv/d")
        );

        // A table committed with the project names no machine's path.

        let refused = bind(
            &mut Bindings::new(),
            &bindings("datasets = '/srv/d'"),
            Path::new("/checkout"),
            "[tool.muru.run.places]",
            Paths::InProject,
        )
        .unwrap_err();
        assert!(
            refused.starts_with(
                "[tool.muru.run.places]: place datasets: \"/srv/d\" is an absolute path"
            ),
            "{refused}"
        );

        // A default is never absolute, and a mode is permission bits.

        assert!(
            check_declarations(&declared(&[("x", "'/srv/x'")]))
                .unwrap_err()
                .contains("is an absolute path")
        );
        assert!(check_declarations(&declared(&[("x", "{ mode = 0o17777 }")])).is_err());
    }

    #[test]
    fn a_machine_wide_place_is_a_releases_only_when_it_is_reached() {
        let source = Path::new("/src/shop");
        let provided = Provided::default();
        let mut shared = Bindings::new();
        bind(
            &mut shared,
            &bindings("research = '/srv/research'\nother = 'research:other'\nlost = 'gone:x'"),
            Path::new("/etc/muru"),
            "[places]",
            Paths::Any,
        )
        .unwrap();
        let places = declared(&[("datasets", "{}"), ("research", "{}")]);
        let mut bound = Bindings::new();
        bind(
            &mut bound,
            &bindings("datasets = 'research:datasets'"),
            Path::new("/srv/site"),
            "[app.shop.places]",
            Paths::Any,
        )
        .unwrap();

        let named = resolve_named(
            &Sources {
                declared: &places,
                bound: &bound,
                shared: Some(&shared),
                used: &[("env X".to_owned(), "other".to_owned())],
                refuse_unused: false,
            },
            source,
            &provided,
            &how,
        )
        .unwrap();

        assert_eq!(
            named.keys().collect::<Vec<_>>(),
            ["datasets", "other", "research"]
        );
        assert_eq!(named["datasets"].path, Path::new("/srv/research/datasets"));
        assert_eq!(named["other"].path, Path::new("/srv/research/other"));
    }

    #[test]
    fn the_closest_name_is_offered_only_when_it_is_close() {
        let names = ["datasets", "reports", "archive"];
        assert_eq!(closest("dataset", names.into_iter()), Some("datasets"));
        assert_eq!(closest("reprots", names.into_iter()), Some("reports"));
        assert_eq!(closest("models", names.into_iter()), None);
        assert_eq!(closest("a", ["b"].into_iter()), None);
    }

    #[test]
    fn a_run_keeps_its_places_by_name_and_a_short_hash() {
        assert_eq!(
            run_places(
                Path::new("/home/me/.local/state/muru"),
                "shop",
                "3f9a1c2e7b40aa11"
            ),
            Path::new("/home/me/.local/state/muru/runs/shop-3f9a1c2e7b40")
        );
    }
}
