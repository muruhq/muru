//! The JSON Schema of each configuration file, generated from the types
//! that parse it, and the configuration reference pages rendered from those
//! schemas (design specification section 18.3).
//!
//! The descriptions are the types' doc comments, with their citations of
//! the design specification and its decision records taken out, since the
//! schema and the pages are read by users. `tests/reference.rs` compares
//! what this generates with the copies committed under docs/, and rewrites
//! them when `MURU_UPDATE_REFERENCE` is set.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;
use schemars::JsonSchema;
use serde_json::{Map, Value};

use crate::{BuildWhen, Document, RunSettings, ToolMuru};

/// The keyword a field's default is described by when it has no single
/// value: `#[schemars(extend("x-default" = "..."))]`.
const DEFAULT_TEXT: &str = "x-default";

/// Where the published schemas live, for their `$id`.
const SCHEMA_BASE: &str = "https://docs.muruhq.dev/en/latest/schema";

/// A configuration file with a schema and a reference page of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    /// The daemon's own configuration file.
    Daemon,
    /// The files `muructl apply` reads, which say what the daemon serves.
    Deployment,
    /// The `[tool.muru]` table of a pyproject.toml, or a muru.toml.
    Project,
    /// muru.local.toml, a developer's own settings for `muructl run`.
    Local,
    /// The file `muructl serve --config` names, an operator's settings
    /// for one deployment.
    Serve,
}

impl File {
    /// Every file, in the order the reference lists them.
    pub const ALL: [File; 5] = [
        File::Daemon,
        File::Deployment,
        File::Project,
        File::Local,
        File::Serve,
    ];

    /// The name of the file's schema and page: `daemon` gives
    /// daemon.schema.json and daemon.md.
    pub fn name(self) -> &'static str {
        match self {
            File::Daemon => "daemon",
            File::Deployment => "deployment",
            File::Project => "project",
            File::Local => "local",
            File::Serve => "serve",
        }
    }

    fn title(self) -> &'static str {
        match self {
            File::Daemon => "The daemon's configuration",
            File::Deployment => "Applied files",
            File::Project => "The project's [tool.muru] table",
            File::Local => "muru.local.toml",
            File::Serve => "The serve file",
        }
    }

    /// The table the file's keys sit in, as its headings name it.
    fn root(self) -> &'static str {
        match self {
            File::Project => "tool.muru",
            File::Daemon | File::Deployment | File::Local | File::Serve => "",
        }
    }

    fn introduction(self) -> &'static str {
        match self {
            File::Daemon => {
                "The keys of the daemon's own configuration file, `muru.toml` in its \
                 configuration directory, which say how the daemon runs: its listeners, \
                 limits, the proxy, compression, secret stores, logs, shutdown, metrics, \
                 events, the dashboard and the overlay webhook. It is read when the \
                 daemon starts and on `muructl daemon reload`. What the daemon serves is \
                 not in this file: an application, a host, a route, an upstream, a \
                 service or an overlay here is refused, with a message that says to give it to \
                 `muructl apply`. Client classes, rate limits and conditions defined \
                 here are the node's: every applied file may use them, and none may \
                 define one of the same name. The client classes' list files are taken \
                 from this file's directory, and every other path is absolute."
            }
            File::Deployment => {
                "The keys of the files `muructl apply` reads, which say what the daemon \
                 serves: applications and their releases, hosts, routes, upstreams, \
                 services and overlays, with the client classes, request filters, rate limits and \
                 conditions that \
                 belong to them. A file of this kind kept beside a project's code is \
                 named `muru.deploy.toml`, since `muru.toml` there is the project's \
                 settings, which have other keys. `muructl deploy` reads a file of that \
                 name in its source directory: the `deployment` key and the `[app.NAME]` \
                 table of the application it deploys, and it refuses one that holds a \
                 release table, another application's table, hosts or routes. A table of the daemon's own \
                 configuration here, such as `[[listener]]` or `[limits]`, is refused. \
                 A client class, request filter, rate limit or condition may not have the name of one \
                 the daemon's own file defines. A relative path is taken from the \
                 file's directory, except a release's own static directories and error \
                 pages, which are taken from its source directory; apply sends the \
                 daemon the absolute paths."
            }
            File::Project => {
                "The keys an application ships with: the `[tool.muru]` table of its \
                 `pyproject.toml`, or the same keys at the top level of a `muru.toml` \
                 beside it. A project with both uses its `muru.toml`: the `[tool.muru]` \
                 table is then not read, and the two are never merged. Every key is optional. A command line flag, or a release \
                 declared to the daemon, takes precedence over the key."
            }
            File::Local => {
                "A developer's own settings for `muructl run`, in `muru.local.toml` beside \
                 the project, which is not committed. Its `[run]` table holds the keys of \
                 `[tool.muru.run]` and takes precedence over them; lists add to the \
                 project's. Its `[[instrumentation]]` entries come before the project's, \
                 and its `tracing`, `lazy_imports` and `import_report` take the place of the project's. \
                 Its `instance` names the instance the other muructl commands run in the \
                 checkout reach. Its `[[static]]` entries each take the place of the project's \
                 entry with the same path prefix, or are added to them."
            }
            File::Serve => {
                "The settings `muructl serve` reads from a file of their own. \
                 `muru.serve.toml` in the project directory holds the settings of the \
                 image, is committed with the project and is read with nothing naming it. \
                 The file `muructl serve --config FILE` or `MURU_SERVE_CONFIG` names holds \
                 the settings of whoever operates one deployment, and is read over it. Both \
                 have this format. Each is read over the project's \
                 own settings: a key it sets takes precedence over the project's, and a key \
                 it leaves out is the project's. A `MURU_SERVE_*` variable takes precedence \
                 over the files, and an option over the variable. Its `[serve]` table holds \
                 the keys of `[tool.muru.serve]`. Its `[places]` and `[vars]` set the \
                 project's named places and values by name, and its `[[static]]` entries \
                 each take the place of the project's entry with the same path prefix, or \
                 are added to them. Its `[[instrumentation]]` entries come before the \
                 project's, and its `tracing`, `lazy_imports` and `import_report` take the \
                 place of the project's. In the `[serve]` table `timeout` and `memory` are \
                 merged with the project's by name, `pass_env` and `access_log_exclude` add \
                 to the project's lists, and `trusted_proxy` and `services` take the place \
                 of the project's. A relative path in the file is taken from the project. \
                 Any other key is refused."
            }
        }
    }
}

/// muru.local.toml as a schema sees it: the `[run]` table, and the one
/// key of `[build]` development reads. The file is parsed by
/// [`crate::parse_local`], which takes the tables apart itself.
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "only its schema is used")]
struct LocalFile {
    /// How `muructl run` serves the project, over `[tool.muru.run]`.
    run: Option<RunSettings>,
    /// When `muructl run` builds the environment.
    build: Option<LocalBuild>,
    /// Instrumentation modules for this machine's runs, before the
    /// project's own.
    instrumentation: Option<Vec<crate::Instrumentation>>,
    /// Tracing with wrapture for this machine's runs, in place of the
    /// project's `tracing`.
    tracing: Option<crate::Tracing>,
    /// Deferring imports with unwrapt for this machine's runs, in place
    /// of the project's `lazy_imports`.
    lazy_imports: Option<bool>,
    /// The import report for this machine's runs, in place of the
    /// project's `import_report`.
    import_report: Option<bool>,
    /// The named instance the muructl commands run in this checkout
    /// reach, such as `muructl deploy` and `muructl status`, unless
    /// `--instance`, `--socket`, `MURU_INSTANCE` or `MURU_SOCKET` names
    /// another; a development run of the checkout still answers the
    /// commands it can. A key of this file alone, never of the project's.
    instance: Option<String>,
    /// Where the project's named places are on this machine, by name,
    /// over `[tool.muru.run.places]`: an absolute path, a path relative
    /// to this file's directory or a place reference, or a table with
    /// `path`, `create` and `mode`.
    places: Option<std::collections::BTreeMap<String, crate::places::Binding>>,
    /// The values of the project's named values on this machine, by
    /// name, over `[tool.muru.run.vars]`: text in which `${place:NAME}`
    /// is a place's absolute path, `${var:NAME}` another named value and
    /// `$$` a `$`.
    vars: Option<std::collections::BTreeMap<String, String>>,
    /// Directories of files this machine's runs serve, each in place of
    /// the project's entry with the same path prefix, or added to them.
    /// A `dir` may be an absolute path.
    #[serde(rename = "static")]
    static_dirs: Option<Vec<crate::StaticDir>>,
    /// Client classes for this machine's runs: rules tried, before the
    /// project's `[[tool.muru.client_class]]`, for each request. A class
    /// here takes the place of the project's class of the same name. A
    /// list file is taken from this file's directory and read again
    /// when it changes.
    client_class: Option<Vec<crate::ClientClass>>,
    /// Request filters for this machine's runs: names for some requests,
    /// which `access_log` and `access_log_exclude` and the lists of
    /// `muructl requests --follow` choose them by. One here takes the
    /// place of the project's filter of the same name.
    request_filter: Option<Vec<crate::RequestFilter>>,
    /// Where the secrets the project names come from on this machine, by
    /// the secret's name: `{ env = "VARIABLE" }` for another variable's
    /// value, or `{ file = "PATH" }` for a file's contents. A secret
    /// with no entry is the variable of its own name in the environment
    /// the run gives the application.
    secrets: Option<std::collections::BTreeMap<String, crate::SecretBinding>>,
}

/// The serve file as a schema sees it. The file is parsed by
/// [`crate::parse_serve_file`], which takes the tables apart itself.
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "only its schema is used")]
struct ServeFile {
    /// How `muructl serve` runs the application in this deployment, over
    /// `[tool.muru.serve]`.
    serve: Option<crate::ServeSettings>,
    /// Where the project's named places are in this deployment, by name,
    /// over `[tool.muru.serve.places]`: an absolute path, a path relative
    /// to the project or a place reference, or a table with `path`,
    /// `create` and `mode`.
    places: Option<std::collections::BTreeMap<String, crate::places::Binding>>,
    /// The values of the project's named values in this deployment, by
    /// name, over `[tool.muru.serve.vars]`: text in which
    /// `${place:NAME}` is a place's absolute path, `${var:NAME}` another
    /// named value and `$$` a `$`.
    vars: Option<std::collections::BTreeMap<String, String>>,
    /// Directories of files the edge serves in this deployment, each in
    /// place of the project's entry with the same path prefix, or added
    /// to them. A `dir` may be an absolute path.
    #[serde(rename = "static")]
    static_dirs: Option<Vec<crate::StaticDir>>,
    /// Instrumentation modules for this deployment, before the project's
    /// own.
    instrumentation: Option<Vec<crate::Instrumentation>>,
    /// Tracing with wrapture in this deployment, in place of the
    /// project's `tracing`.
    tracing: Option<crate::Tracing>,
    /// Deferring imports with unwrapt in this deployment, in place of the
    /// project's `lazy_imports`.
    lazy_imports: Option<bool>,
    /// The import report in this deployment, in place of the project's
    /// `import_report`.
    import_report: Option<bool>,
    /// Client classes in this deployment. Those of muru.serve.toml are
    /// tried before the project's `[[tool.muru.client_class]]`, and
    /// those of the file `--config` names before both. A class takes
    /// the place of a class of the same name below it. A list file is
    /// taken from the directory of the file that names it and read
    /// again when it changes.
    client_class: Option<Vec<crate::ClientClass>>,
    /// Request filters in this deployment: names for some requests,
    /// which `access_log` and `access_log_exclude` and the lists of
    /// `muructl requests --follow` choose them by. One in the file
    /// `--config` names takes the place of one of its name in
    /// muru.serve.toml.
    request_filter: Option<Vec<crate::RequestFilter>>,
    /// Where the secrets the project names come from in this deployment,
    /// by the secret's name: `{ env = "VARIABLE" }` for another
    /// variable's value, or `{ file = "PATH" }` for a file's contents. A
    /// secret with no entry is the container's variable of its own name.
    secrets: Option<std::collections::BTreeMap<String, crate::SecretBinding>>,
}

/// The `[build]` table of muru.local.toml.
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "only its schema is used")]
struct LocalBuild {
    /// When the environment is built before the application starts.
    when: Option<BuildWhen>,
}

/// The top-level keys of a document that say what the daemon serves, and
/// belong to applied files alone (ADR 0079). Every other key but the
/// shared ones is the daemon's own.
pub const DEPLOYMENT_TABLES: [&str; 8] = [
    "deployment",
    "snapshot",
    "app",
    "host",
    "route",
    "upstream",
    "service",
    "overlay",
];

/// The top-level keys both files take: the daemon's file defines them
/// for the node, and an applied file for what it declares.
pub const SHARED_TABLES: [&str; 4] = ["client_class", "request_filter", "rate_limit", "condition"];

/// Keep the top-level properties `keep` accepts, and of the definitions
/// only those the kept properties still reach.
fn keep_top_level(schema: &mut Value, keep: &dyn Fn(&str) -> bool) {
    let Value::Object(object) = schema else {
        return;
    };

    if let Some(Value::Object(properties)) = object.get_mut("properties") {
        properties.retain(|key, _| keep(key));
    }

    // Follow the references from what is left, definition by definition.

    let mut reached = BTreeSet::new();
    let mut queue = VecDeque::new();
    collect_references(object.get("properties"), &mut queue);

    while let Some(name) = queue.pop_front() {
        if !reached.insert(name.clone()) {
            continue;
        }

        collect_references(
            object
                .get("$defs")
                .and_then(|definitions| definitions.get(&name)),
            &mut queue,
        );
    }

    if let Some(Value::Object(definitions)) = object.get_mut("$defs") {
        definitions.retain(|name, _| reached.contains(name));
    }
}

/// The definitions a part of a schema refers to, by name.
fn collect_references(value: Option<&Value>, found: &mut VecDeque<String>) {
    match value {
        Some(Value::Object(object)) => {
            for (key, value) in object {
                match (key.as_str(), value) {
                    ("$ref", Value::String(reference)) => {
                        found.extend(reference.strip_prefix("#/$defs/").map(str::to_owned));
                    }
                    _ => collect_references(Some(value), found),
                }
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                collect_references(Some(item), found);
            }
        }
        _ => {}
    }
}

/// The file's JSON Schema, with descriptions for users.
pub fn json_schema(file: File) -> Value {
    let generator = schemars::generate::SchemaSettings::draft2020_12().into_generator();

    let schema = match file {
        File::Daemon | File::Deployment => generator.into_root_schema_for::<Document>(),
        File::Project => generator.into_root_schema_for::<ToolMuru>(),
        File::Local => generator.into_root_schema_for::<LocalFile>(),
        File::Serve => generator.into_root_schema_for::<ServeFile>(),
    };

    let mut value = schema.to_value();

    // The daemon's file and applied files are parsed as one document, and
    // each takes its own tables of it (ADR 0079).

    match file {
        File::Daemon => keep_top_level(&mut value, &|key| !DEPLOYMENT_TABLES.contains(&key)),
        File::Deployment => keep_top_level(&mut value, &|key| {
            DEPLOYMENT_TABLES.contains(&key) || SHARED_TABLES.contains(&key)
        }),
        File::Project => drop_operator_caps(&mut value),
        File::Local => {}
        File::Serve => drop_serve_file_tables(&mut value),
    }

    drop_null(&mut value);
    clean_descriptions(&mut value);

    if let Value::Object(object) = &mut value {
        let mut ordered = Map::new();
        ordered.insert(
            "$schema".into(),
            object.remove("$schema").unwrap_or_default(),
        );
        ordered.insert(
            "$id".into(),
            Value::String(format!("{SCHEMA_BASE}/{}.schema.json", file.name())),
        );
        ordered.insert("title".into(), Value::String(file.title().into()));
        object.remove("title");
        ordered.extend(std::mem::take(object));
        *object = ordered;
    }

    value
}

/// A project's run and serve tables without `limits`, which is a table
/// of muru.local.toml and of the serve file alone (ADR 0110): caps are
/// the operator's.
fn drop_operator_caps(schema: &mut Value) {
    for table in ["RunSettings", "ServeSettings"] {
        let properties = schema
            .get_mut("$defs")
            .and_then(|definitions| definitions.get_mut(table))
            .and_then(|table| table.get_mut("properties"));

        if let Some(Value::Object(properties)) = properties {
            properties.remove("limits");
        }
    }

    if let Some(Value::Object(definitions)) = schema.get_mut("$defs") {
        definitions.remove("RequestCaps");
    }
}

/// The serve file's `[serve]` table without the three keys that sit at
/// the file's top level there, as `[places]`, `[vars]` and `[[static]]`.
fn drop_serve_file_tables(schema: &mut Value) {
    let properties = schema
        .get_mut("$defs")
        .and_then(|definitions| definitions.get_mut("ServeSettings"))
        .and_then(|table| table.get_mut("properties"));

    if let Some(Value::Object(properties)) = properties {
        properties.retain(|key, _| !matches!(key.as_str(), "places" | "vars" | "static"));
    }
}

/// The keys the file takes at its top level.
pub fn top_level_keys(file: File) -> BTreeSet<String> {
    json_schema(file)
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default()
}

/// Citations of the design specification left in the file's descriptions
/// after cleaning, which a doc comment must be reworded to drop.
pub fn citations(file: File) -> Vec<String> {
    let mut found = Vec::new();
    collect_citations(&json_schema(file), &mut found);
    found
}

fn collect_citations(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if key == "description" {
                    if let Value::String(text) = value
                        && CITATION.is_match(text)
                    {
                        found.push(text.clone());
                    }
                } else {
                    collect_citations(value, found);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_citations(item, found);
            }
        }
        _ => {}
    }
}

static CITATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:sections? \d|appendix [a-z]\b|appendices|ADRs? \d|design specification)")
        .expect("a valid pattern")
});

/// One part of a parenthesis that only cites: "section 6.13", "sections
/// 7.2 and 7.4", "ADR 0033", "appendix C".
static CITING_PART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:see )?(?:the )?(?:design specification,? )?(?:sections? [\d.]+(?:(?:,| and| or) [\d.]+)*|appendix [a-z]|ADRs? \d+(?:(?:,| and) \d+)*)$",
    )
    .expect("a valid pattern")
});

static PARENTHESIS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r" ?\(([^()]*)\)").expect("a valid pattern"));

static LEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Section [\d.]+: (.)").expect("a valid pattern"));

/// Take out the null an optional key's schema allows: TOML has no null,
/// and leaving the key out is how it is not given.
fn drop_null(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(Value::Array(kinds)) = object.get_mut("type") {
                kinds.retain(|kind| kind != "null");

                if kinds.len() == 1 {
                    let kind = kinds.remove(0);
                    object.insert("type".into(), kind);
                }
            }

            for key in ["anyOf", "oneOf"] {
                if let Some(Value::Array(variants)) = object.get_mut(key) {
                    variants.retain(|variant| variant.get("type") != Some(&Value::from("null")));

                    if variants.len() == 1 {
                        let only = variants.remove(0);
                        object.remove(key);

                        if let Value::Object(only) = only {
                            for (name, value) in only {
                                object.entry(name).or_insert(value);
                            }
                        }
                    }
                }
            }

            object.values_mut().for_each(drop_null);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_null),
        _ => {}
    }
}

fn clean_descriptions(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, value) in object.iter_mut() {
                if key == "description" {
                    if let Value::String(text) = value {
                        *text = clean_description(text);
                    }
                } else {
                    clean_descriptions(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(clean_descriptions),
        _ => {}
    }
}

/// A doc comment as a user reads it: paragraphs on one line each, and the
/// citations taken out.
pub fn clean_description(text: &str) -> String {
    let joined = text
        .split("\n\n")
        .map(|paragraph| paragraph.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n\n");

    let uncited = PARENTHESIS.replace_all(&joined, |captures: &regex::Captures<'_>| {
        let kept: Vec<&str> = captures[1]
            .split([',', ';'])
            .map(str::trim)
            .filter(|part| !CITING_PART.is_match(part))
            .collect();

        if kept.len() == captures[1].split([',', ';']).count() {
            captures[0].to_string()
        } else if kept.is_empty() {
            String::new()
        } else {
            format!(" ({})", kept.join(", "))
        }
    });

    LEADING
        .replace(&uncited, |captures: &regex::Captures<'_>| {
            captures[1].to_uppercase()
        })
        .into_owned()
}

/// The file's reference page, in MyST Markdown.
pub fn reference(file: File) -> String {
    let schema = json_schema(file);
    let definitions = schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut page = Page {
        file,
        definitions: &definitions,
        placed: BTreeMap::new(),
        second: BTreeSet::new(),
        described: BTreeSet::new(),
        used: BTreeMap::new(),
        text: String::new(),
    };

    page.place(&schema);
    page.table(file.root(), &schema, None);

    let mut text = format!(
        "<!-- Generated from crates/muru-config by tests/reference.rs; do not edit. -->\n\n\
         # {}\n\n{}\n\n\
         The JSON Schema of the same keys, for an editor that checks TOML against one, is \
         `{SCHEMA_BASE}/{}.schema.json`.\n\n\
         [Configuration](../../how-it-works/configuration.md) says which settings are the \
         node's and which are one application's, and how this file is laid with the \
         others.\n\n",
        file.title(),
        file.introduction(),
        file.name(),
    );
    text.push_str(page.text.trim_end());
    text.push('\n');
    text
}

/// A table below a key: where it sits, and the definition it is.
struct Child {
    path: String,
    definition: String,
}

/// A reference page being built. A table used in several places is
/// described once, under the shortest path it has, and linked from the
/// others.
struct Page<'a> {
    file: File,
    definitions: &'a Map<String, Value>,
    /// The path each definition is described under.
    placed: BTreeMap<String, String>,
    /// The definitions described under a path another definition was
    /// placed at first, as the table forms of one value are: an `env`
    /// value's secret and its place. Each has a label of its own.
    second: BTreeSet<String>,
    /// The definitions described so far.
    described: BTreeSet<String>,
    /// The paths each definition is used at.
    used: BTreeMap<String, Vec<String>>,
    text: String,
}

impl Page<'_> {
    /// Decide where each table is described: breadth first, so the
    /// shortest path to it wins.
    fn place(&mut self, root: &Value) {
        let mut queue = VecDeque::from([(self.file.root().to_string(), root)]);

        while let Some((path, schema)) = queue.pop_front() {
            for child in self.children(&path, schema) {
                let used = self.used.entry(child.definition.clone()).or_default();

                if !used.contains(&child.path) {
                    used.push(child.path.clone());
                }

                if self.placed.contains_key(&child.definition) {
                    continue;
                }

                if self.placed.values().any(|path| path == &child.path) {
                    self.second.insert(child.definition.clone());
                }

                self.placed
                    .insert(child.definition.clone(), child.path.clone());

                if let Some(target) = self.definitions.get(&child.definition) {
                    queue.push_back((child.path, target));
                }
            }
        }
    }

    fn children(&self, path: &str, schema: &Value) -> Vec<Child> {
        let mut children = Vec::new();

        for (key, property) in properties(resolve(self.definitions, schema)) {
            self.kind(&join(path, key), property, &mut children);
        }

        children
    }

    /// Describe the table at `path`, then the tables placed below it.
    fn table(&mut self, path: &str, schema: &Value, definition: Option<&str>) {
        let definitions = self.definitions;
        let schema = resolve(definitions, schema);
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let title = if path.is_empty() {
            "Top level".to_string()
        } else {
            heading(path)
        };
        let _ = writeln!(
            self.text,
            "({})=\n## {title}\n",
            self.label_of(definition, path)
        );

        if let Some(definition) = definition {
            if let Some(description) = schema.get("description").and_then(Value::as_str) {
                let _ = writeln!(self.text, "{}\n", description.replace("\n\n", " "));
            }

            let others: Vec<String> = self
                .used
                .get(definition)
                .into_iter()
                .flatten()
                .filter(|other| *other != path)
                .map(|other| heading(other))
                .collect();

            if !others.is_empty() {
                let _ = writeln!(
                    self.text,
                    "The same keys apply at {}.\n",
                    list(&others, "and")
                );
            }
        }

        let _ = writeln!(
            self.text,
            "| Key | Type | Default | Description |\n| --- | --- | --- | --- |"
        );
        let mut children = Vec::new();

        for (key, property) in properties(schema) {
            let kind = self.kind(&join(path, key), property, &mut children);
            let mut description = property
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .replace("\n\n", " ");

            if let Some(values) = self.values(property) {
                description = format!("{description} {values}");
            }

            let _ = writeln!(
                self.text,
                "| `{key}` | {kind} | {} | {} |",
                if required.contains(&key.as_str()) {
                    "required".to_string()
                } else {
                    default(property).replace('|', "\\|")
                },
                description.trim().replace('|', "\\|")
            );
        }

        self.text.push('\n');

        for child in children {
            if self.placed.get(&child.definition) != Some(&child.path)
                || !self.described.insert(child.definition.clone())
            {
                continue;
            }

            if let Some(target) = definitions.get(&child.definition) {
                self.table(&child.path, target, Some(&child.definition));
            }
        }
    }

    /// The type of the key at `path`, as the table shows it, noting any
    /// table below it in `children`.
    fn kind(&self, path: &str, property: &Value, children: &mut Vec<Child>) -> String {
        if let Some(definition) = reference_name(property) {
            let Some(target) = self.definitions.get(definition) else {
                return "any".to_string();
            };

            if target.get("properties").is_none() {
                return self.kind(path, target, children);
            }

            children.push(Child {
                path: path.to_string(),
                definition: definition.to_string(),
            });
            return format!("table, {}", self.link(definition, path));
        }

        match property.get("type").and_then(Value::as_str) {
            Some("array") => {
                let items = property.get("items").unwrap_or(&Value::Null);
                let is_table = reference_name(items)
                    .and_then(|definition| self.definitions.get(definition))
                    .is_some_and(|target| target.get("properties").is_some());

                if is_table {
                    let item = self.kind(&format!("[{path}]"), items, children);
                    format!("array of {}", plural(&item))
                } else {
                    format!("array of {}", plural(&self.kind(path, items, children)))
                }
            }
            Some("object") => match property.get("additionalProperties") {
                Some(values) if values.is_object() => {
                    let key = path.rsplit('.').next().unwrap_or(path);
                    let placeholder = placeholder(key);
                    let value = self.kind(&format!("{path}.{placeholder}"), values, children);
                    format!("table of {}", plural(&value))
                }
                _ => "table".to_string(),
            },
            Some(kind) => kind.to_string(),
            None => {
                let variants = property
                    .get("oneOf")
                    .or_else(|| property.get("anyOf"))
                    .and_then(Value::as_array);
                let Some(variants) = variants else {
                    return "any".to_string();
                };

                let mut kinds: Vec<String> = Vec::new();

                for variant in variants {
                    let kind = if variant.get("const").is_some() || variant.get("enum").is_some() {
                        "string".to_string()
                    } else {
                        self.kind(path, variant, children)
                    };

                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }

                kinds.join(" or ")
            }
        }
    }

    /// The values a key takes when it is one of a set, as a sentence, with
    /// what each means when the type says.
    fn values(&self, property: &Value) -> Option<String> {
        let property = resolve(self.definitions, property);

        if property.get("type").and_then(Value::as_str) == Some("array") {
            return self.values(property.get("items")?);
        }

        if let Some(values) = property.get("enum").and_then(Value::as_array) {
            let names: Vec<String> = values
                .iter()
                .filter_map(Value::as_str)
                .map(|value| format!("`{value}`"))
                .collect();
            return Some(format!("One of {}.", list(&names, "or")));
        }

        let variants = property.get("oneOf").and_then(Value::as_array)?;
        let mut described = Vec::new();
        let mut names = Vec::new();

        for variant in variants {
            let values: Vec<&str> = match variant.get("const") {
                Some(Value::String(value)) => vec![value.as_str()],
                _ => variant
                    .get("enum")
                    .and_then(Value::as_array)
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default(),
            };

            if values.is_empty() {
                return None;
            }

            let quoted: Vec<String> = values.iter().map(|value| format!("`{value}`")).collect();
            names.extend(quoted.iter().cloned());

            if let Some(description) = variant.get("description").and_then(Value::as_str) {
                let description = description.replace("\n\n", " ");
                described.push(format!(
                    "{}: {}",
                    list(&quoted, "or"),
                    sentence(&description)
                ));
            }
        }

        if described.len() == variants.len() {
            Some(described.join(" "))
        } else {
            Some(format!("One of {}.", list(&names, "or")))
        }
    }

    /// A link to the section describing a definition.
    fn link(&self, definition: &str, path: &str) -> String {
        let path = self.placed.get(definition).map_or(path, String::as_str);
        format!(
            "{{ref}}`{} <{}>`",
            heading(path).replace('`', ""),
            self.label_of(Some(definition), path)
        )
    }

    /// The label of the table at `path` that `definition` describes:
    /// the path's, with the definition's name when another table is
    /// described at the same path.
    fn label_of(&self, definition: Option<&str>, path: &str) -> String {
        match definition.filter(|definition| self.second.contains(*definition)) {
            Some(definition) => {
                format!("{}-{}", self.label(path), definition.to_ascii_lowercase())
            }
            None => self.label(path),
        }
    }

    fn label(&self, path: &str) -> String {
        let mut label = format!("config-{}", self.file.name());

        for part in path.split(|c: char| !c.is_ascii_alphanumeric()) {
            if !part.is_empty() {
                label.push('-');
                label.push_str(&part.to_ascii_lowercase());
            }
        }

        label
    }
}

/// A key's default as the table shows it: the value as TOML writes it, or
/// a phrase when it depends on where the setting is used.
fn default(property: &Value) -> String {
    let empty = |value: &Value| match value {
        Value::Array(items) => items.is_empty(),
        Value::Object(entries) => entries.is_empty(),
        _ => false,
    };

    if let Some(value) = property.get("default").filter(|value| !empty(value)) {
        return format!("`{}`", toml_value(value));
    }

    property
        .get(DEFAULT_TEXT)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn toml_value(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(toml_value).collect();
            format!("[{}]", items.join(", "))
        }
        other => other.to_string(),
    }
}

fn properties(schema: &Value) -> impl Iterator<Item = (&String, &Value)> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

fn resolve<'a>(definitions: &'a Map<String, Value>, schema: &'a Value) -> &'a Value {
    match reference_name(schema) {
        Some(definition) => definitions.get(definition).unwrap_or(schema),
        None => schema,
    }
}

fn reference_name(schema: &Value) -> Option<&str> {
    schema.get("$ref")?.as_str()?.strip_prefix("#/$defs/")
}

/// The path of `key` in the table at `path`. A key of an array of tables
/// belongs to its last entry, which TOML names by the array's path.
fn join(path: &str, key: &str) -> String {
    let path = path.trim_start_matches('[').trim_end_matches(']');

    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

/// A table's heading: `[path]`, or `[[path]]` for an array of tables,
/// whose path carries its own brackets.
fn heading(path: &str) -> String {
    format!("`[{path}]`")
}

/// What the keys of a table of tables stand for in its path.
fn placeholder(key: &str) -> &'static str {
    match key {
        "release" => "ID",
        "error_pages" => "STATUS",
        _ => "NAME",
    }
}

/// A type as the type of several things: "strings", "tables, ...".
fn plural(kind: &str) -> String {
    kind.split(" or ")
        .map(|kind| match kind.split_once(", ") {
            Some((word, rest)) => format!("{}, {rest}", plural_word(word)),
            None => plural_word(kind),
        })
        .collect::<Vec<_>>()
        .join(" or ")
}

fn plural_word(word: &str) -> String {
    match word {
        "any" => "any values".to_string(),
        word if word.starts_with("array of ") => format!("arrays of {}", &word[9..]),
        word => format!("{word}s"),
    }
}

/// Items as a sentence lists them: "a, b or c".
fn list(items: &[String], conjunction: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} {conjunction} {last}", rest.join(", ")),
    }
}

fn sentence(text: &str) -> String {
    let text = text.trim();

    if text.ends_with('.') {
        text.to_string()
    } else {
        format!("{text}.")
    }
}
