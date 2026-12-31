//! `--print-config` (design specification sections 13.1 and 13.9): the
//! settings a `muructl run` or a `muructl serve` would use, each with
//! where it came from, written in the shape of the project's own file so
//! the two can be read side by side.

use std::fmt::Write as _;

use serde::Serialize;

/// What a setting is called when nothing sets it.
pub(crate) const DEFAULT: &str = "default";
/// What a setting is called when a flag sets it.
pub(crate) const COMMAND_LINE: &str = "command line";

/// One setting: its key, its value and where the value came from.
pub struct Row {
    key: &'static str,
    value: toml::Value,
    source: String,
}

/// Issue 1170: a path the command reads for the project, as the report
/// shows it. A relative one is shown as the absolute path it names, from
/// `base`, so the reader need not know the rule or the directory. None
/// of these settings takes a place reference: those are in the tables
/// the report leaves to the file, and the place lines resolve them.
fn shown(text: &str, base: &std::path::Path) -> String {
    if text.is_empty() {
        return String::new();
    }

    base.join(text).display().to_string()
}

/// A `python` value as the report shows it (issue 1170): a path as the
/// absolute path it names, and a request as written.
fn shown_python(text: &str, project: &std::path::Path) -> String {
    match muru_provision::Python::parse(text, project) {
        muru_provision::Python::Path(path) => path.display().to_string(),
        muru_provision::Python::Request(_) => text.to_owned(),
    }
}

/// The settings a run or a serve uses, as its report sets them out: the
/// application's own, then the command's table.
pub struct Settings {
    /// What the report says before the settings.
    notes: Vec<String>,
    /// The application's settings.
    top: Vec<Row>,
    /// The command's table: `run` or `serve`.
    section: &'static str,
    /// The settings of the command's table.
    rows: Vec<Row>,
    /// What the report says after the settings.
    trailer: Vec<String>,
}

impl Settings {
    /// The settings of the command's table, each its key and its value,
    /// whatever set it.
    pub fn section_values(&self) -> Vec<(String, String)> {
        self.rows
            .iter()
            .map(|row| (row.key.to_owned(), row.value.to_string()))
            .collect()
    }

    /// Each setting as a line of `muructl deployment show --effective`, which
    /// reads `SCOPE: KEY = VALUE (SOURCE)`, with those of the command's
    /// table under its name, as `run.port`.
    pub fn layers(&self, scope: &str) -> Vec<String> {
        let top = self.top.iter().map(|row| (row.key.to_owned(), row));
        let rows = self
            .rows
            .iter()
            .map(|row| (format!("{}.{}", self.section, row.key), row));

        top.chain(rows)
            .map(|(key, row)| {
                let value = match &row.value {
                    toml::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };

                format!("{scope}: {key} = {value} ({})", row.source)
            })
            .collect()
    }
}

impl Row {
    /// A setting, or none for a value TOML cannot write.
    pub fn new(
        key: &'static str,
        value: impl Serialize,
        source: impl Into<String>,
    ) -> Option<Self> {
        Some(Self {
            key,
            value: toml::Value::try_from(value).ok()?,
            source: source.into(),
        })
    }
}

/// The tables as they were read, kept so that which of them set a key
/// can be asked once they have been merged.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    /// The project's settings.
    pub table: serde_json::Value,
    /// The project's run table.
    pub run: serde_json::Value,
    /// The run table of muru.local.toml.
    pub local: serde_json::Value,
}

impl Layers {
    /// The tables as they were read.
    pub fn new(
        table: &muru_config::ToolMuru,
        run: &muru_config::RunSettings,
        local: &muru_config::RunSettings,
    ) -> Self {
        Self {
            table: serde_json::to_value(table).unwrap_or_default(),
            run: serde_json::to_value(run).unwrap_or_default(),
            local: serde_json::to_value(local).unwrap_or_default(),
        }
    }
}

/// Whether a table sets a key: an absent key, an empty list and an empty
/// table set nothing.
fn has(table: &serde_json::Value, key: &str) -> bool {
    match table.get(key) {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Array(items)) => !items.is_empty(),
        Some(serde_json::Value::Object(object)) => !object.is_empty(),
        Some(_) => true,
    }
}

/// How the project's settings are named: the table of a pyproject.toml,
/// or the file itself.
pub fn table_name(source: Option<&std::path::Path>, table: &str) -> String {
    match source {
        Some(path)
            if path
                .file_name()
                .is_some_and(|name| name == "pyproject.toml") =>
        {
            let inner = if table.is_empty() {
                "tool.muru".to_owned()
            } else {
                format!("tool.muru.{table}")
            };
            format!("[{inner}] in {}", path.display())
        }
        Some(path) if table.is_empty() => path.display().to_string(),
        Some(path) => format!("[{table}] in {}", path.display()),
        None => "the project".to_owned(),
    }
}

/// The report: a comment saying what it is, the application's settings,
/// then the command's own table.
fn render(settings: &Settings) -> String {
    let Settings {
        notes,
        top,
        section,
        rows,
        trailer,
    } = settings;
    let mut out =
        format!("# The settings this muructl {section} would use, and where each came from.\n");

    for note in notes {
        let _ = writeln!(out, "# {note}");
    }

    let block = |out: &mut String, rows: &[Row]| {
        let lines: Vec<(String, &str)> = rows
            .iter()
            .map(|row| (format!("{} = {}", row.key, row.value), row.source.as_str()))
            .collect();

        // The sources line up, unless one long value would push them
        // all off the screen.

        let width = lines
            .iter()
            .map(|(line, _)| line.len())
            .filter(|length| *length <= 44)
            .max()
            .unwrap_or(0);

        for (line, source) in lines {
            let _ = writeln!(out, "{line:<width$}    # {source}");
        }
    };

    out.push('\n');
    block(&mut out, top);
    let _ = writeln!(out, "\n[{section}]");
    block(&mut out, rows);

    if !trailer.is_empty() {
        out.push('\n');
    }

    for line in trailer {
        let _ = writeln!(out, "# {line}");
    }

    out
}

/// The tables of the project's settings that no flag changes, which are
/// used as the file has them.
fn other_tables(table: &serde_json::Value, shown: &[Row]) -> Vec<String> {
    let Some(object) = table.as_object() else {
        return Vec::new();
    };

    object
        .iter()
        .filter(|(key, value)| {
            !matches!(key.as_str(), "run" | "serve")
                && !shown.iter().any(|row| row.key == key.as_str())
                && has(table, key)
                && (value.is_object() || value.is_array())
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// The note that names those tables.
fn other_tables_note(tables: &[String], source: Option<&std::path::Path>) -> Vec<String> {
    match (tables.is_empty(), source) {
        (false, Some(path)) => vec![format!(
            "Used as {} has them: {}.",
            path.display(),
            tables.join(", ")
        )],
        _ => Vec::new(),
    }
}

/// The keys of the run table a detour does not use, and never refuses
/// (section 13.12): its listener, its certificate, its hosts, its
/// compression and what is measured, which the daemon's edge has instead.
pub const NOT_USED_BY_A_DETOUR: [&str; 9] = [
    "port",
    "https",
    "https_only",
    "https_port",
    "tls_cert",
    "tls_key",
    "hosts",
    "compression",
    "request_cpu",
];

/// `muructl detour run --print-config`: the run's settings as `muructl
/// run` reads them, with the keys a detour does not use marked so.
pub fn for_detour(args: &crate::RunArgs, resolved: &crate::Resolved, interpreter: &str) -> String {
    let mut settings = run_settings(args, resolved);
    mark_not_used_by_a_detour(&mut settings);
    settings
        .trailer
        .insert(0, format!("The interpreter is {interpreter}."));
    render(&settings).replacen("muructl run would use", "muructl detour run would use", 1)
}

/// Mark the run table's keys a detour does not use, and say why once.
fn mark_not_used_by_a_detour(settings: &mut Settings) {
    for row in &mut settings.rows {
        if NOT_USED_BY_A_DETOUR.contains(&row.key) {
            row.source = format!("{}; not used by a detour", row.source);
        }
    }

    settings.trailer.push(
        "A detour has no listener, certificate or hosts of its own, and the daemon's edge \
         compresses its responses, so the keys marked are not used."
            .to_owned(),
    );
}

/// `muructl run --print-config`: the flags over muru.local.toml over the
/// project's run table over the defaults, and the application's settings
/// from the flags over the project's table.
pub fn for_run(args: &crate::RunArgs, resolved: &crate::Resolved, interpreter: &str) -> String {
    let mut settings = run_settings(args, resolved);
    settings
        .trailer
        .insert(0, format!("The interpreter is {interpreter}."));
    render(&settings)
}

/// The settings a `muructl run` uses, each with where it came from.
pub fn run_settings(args: &crate::RunArgs, resolved: &crate::Resolved) -> Settings {
    let layers = &resolved.layers;
    let serving = &resolved.serving;
    let source = resolved.source.as_deref();
    let project = table_name(source, "");
    let run_table = table_name(source, "run");
    let local = serving
        .local
        .as_ref()
        .map(|path| format!("[run] in {}", path.display()));

    let app = |flag: bool, key: &str| -> String {
        if flag {
            COMMAND_LINE.to_owned()
        } else if has(&layers.table, key) {
            project.clone()
        } else {
            DEFAULT.to_owned()
        }
    };

    // One value: the highest layer that sets it.

    let run = |flag: bool, key: &str| -> String {
        if flag {
            COMMAND_LINE.to_owned()
        } else if let (true, Some(local)) = (has(&layers.local, key), &local) {
            local.clone()
        } else if has(&layers.run, key) {
            run_table.clone()
        } else {
            DEFAULT.to_owned()
        }
    };

    // A list: every layer that adds to it.

    let list = |flag: bool, key: &str| -> String {
        let mut from = Vec::new();

        if has(&layers.run, key) {
            from.push(run_table.clone());
        }

        if let (true, Some(local)) = (has(&layers.local, key), &local) {
            from.push(local.clone());
        }

        if flag {
            from.push(COMMAND_LINE.to_owned());
        }

        from.join(", then ")
    };

    let single = args.single;
    let entrypoint_given = args.app.as_deref() == Some(resolved.entrypoint.as_str());

    let mut top = vec![
        Row::new(
            "entrypoint",
            &resolved.entrypoint,
            app(entrypoint_given, "entrypoint"),
        ),
        Row::new(
            "interface",
            resolved.interface.as_str(),
            app(args.interface.is_some(), "interface"),
        ),
        Row::new(
            "factory",
            resolved.factory.is_some(),
            app(args.factory, "factory"),
        ),
        Row::new(
            "processes",
            resolved.processes,
            app(single || args.processes.is_some(), "processes"),
        ),
        Row::new(
            "threads",
            resolved.threads,
            app(single || args.threads.is_some(), "threads"),
        ),
        Row::new(
            "sync_threads",
            resolved.sync_threads,
            app(args.sync_threads.is_some(), "sync_threads"),
        ),
        Row::new(
            "loop",
            resolved.event_loop,
            app(args.event_loop.is_some(), "loop"),
        ),
        Row::new(
            "concurrency",
            resolved.concurrency,
            app(args.concurrency.is_some(), "concurrency"),
        ),
        Row::new(
            "preload",
            resolved.preload,
            app(args.preload.is_some(), "preload"),
        ),
    ];

    if let Some(hooks) = &resolved.hooks {
        top.push(Row::new("hooks", hooks, app(args.hooks.is_some(), "hooks")));
    }

    if !resolved.preload_modules.is_empty() {
        top.push(Row::new(
            "preload_modules",
            &resolved.preload_modules,
            app(false, "preload_modules"),
        ));
    }

    // Section 6.15: muru.local.toml's instrumentation entries come before
    // the project's, so the row names both when both give some.

    if !resolved.instrumentation.is_empty() {
        top.push(Row::new(
            "instrumentation",
            &resolved.instrumentation,
            instrumentation_source(resolved, &project),
        ));
    }

    // Section 11.6: tracing, from a flag, muru.local.toml, the run table
    // or the project, and the entrypoint's request middleware.

    if let Some(tracing) = &resolved.tracing {
        let source = match &resolved.tracing_from_local {
            _ if args.tracing || args.no_tracing => COMMAND_LINE.to_owned(),
            Some(path) => path.display().to_string(),
            None => match &local {
                Some(local) if has(&layers.local, "tracing") => local.clone(),
                _ if has(&layers.run, "tracing") => run_table.clone(),
                _ => project.clone(),
            },
        };

        top.push(Row::new("tracing", tracing, source));
    }

    if let Some(middleware) = resolved.tracing_middleware {
        top.push(Row::new("tracing_middleware", middleware, project.clone()));
    }

    // Section 6.17: deferring imports, from muru.local.toml or the project,
    // and section 6.18: the import report, from where tracing may come.

    if let Some(lazy_imports) = resolved.lazy_imports {
        let source = match &resolved.lazy_imports_from_local {
            Some(path) => path.display().to_string(),
            None => project.clone(),
        };

        top.push(Row::new("lazy_imports", lazy_imports, source));
    }

    if let Some(import_report) = resolved.import_report {
        let source = match &resolved.import_report_from_local {
            _ if args.import_report || args.no_import_report => COMMAND_LINE.to_owned(),
            Some(path) => path.display().to_string(),
            None => match &local {
                Some(local) if has(&layers.local, "import_report") => local.clone(),
                _ if has(&layers.run, "import_report") => run_table.clone(),
                _ => project.clone(),
            },
        };

        top.push(Row::new("import_report", import_report, source));
    }

    if let Some(python) = args.python.as_ref().or(resolved.python.as_ref()) {
        top.push(Row::new(
            "python",
            shown_python(python, &resolved.project),
            app(args.python.is_some(), "python"),
        ));
    }

    if let Some(requests) = resolved.max_requests {
        top.push(Row::new(
            "max_requests",
            requests,
            app(args.max_requests.is_some(), "max_requests"),
        ));
    }

    // The flag of the same name is the whole run's, and not the release's.

    if resolved.max_queued_requests > 0 {
        top.push(Row::new(
            "max_queued_requests",
            resolved.max_queued_requests,
            app(false, "max_queued_requests"),
        ));
    }

    if let Some(us) = resolved.switch_interval_us {
        top.push(Row::new(
            "switch_interval",
            muru_config::format_switch_interval(us),
            app(args.switch_interval.is_some(), "switch_interval"),
        ));
    }

    if let Some(lifetime) = resolved.max_lifetime {
        top.push(Row::new(
            "max_lifetime",
            muru_config::format_duration(lifetime),
            app(args.max_lifetime.is_some(), "max_lifetime"),
        ));
    }

    top.push(Row::new(
        "max_surge",
        resolved.max_surge,
        app(args.max_surge.is_some(), "max_surge"),
    ));
    top.push(Row::new(
        "max_unavailable",
        resolved.max_unavailable,
        app(args.max_unavailable.is_some(), "max_unavailable"),
    ));

    let top: Vec<Row> = top.into_iter().flatten().collect();
    let (http, https) = crate::addresses(args, serving);

    let port = |port: Option<crate::Port>, address: std::net::SocketAddr| match port {
        Some(crate::Port::Auto) => toml::Value::String("auto".to_owned()),
        _ => toml::Value::Integer(i64::from(address.port())),
    };

    let reload = if !args.reload && !args.no_reload && args.public {
        "default under --public".to_owned()
    } else {
        run(args.reload || args.no_reload, "reload")
    };

    // Issue 1170: a path of the project's is shown as the directory or
    // file it names.

    let path = |path: &std::path::Path| shown(&path.display().to_string(), &resolved.project);

    let mut rows = vec![
        Row::new(
            "port",
            port(serving.port, http),
            run(args.port.is_some(), "port"),
        ),
        Row::new(
            "https",
            serving.https,
            run(args.https || args.no_https, "https"),
        ),
        Row::new(
            "https_only",
            serving.https_only,
            run(args.https_only || args.no_https_only, "https_only"),
        ),
    ];

    if serving.tls() {
        rows.push(Row::new(
            "https_port",
            port(serving.https_port, https),
            run(args.https_port.is_some(), "https_port"),
        ));
    }

    // A certificate of the store is written as it was given, and not
    // as a file of the project.

    if let Some(certificate) = &serving.tls_cert {
        let reference = certificate
            .to_str()
            .filter(|text| text.starts_with(muru_config::CERTS_PREFIX));

        rows.push(Row::new(
            "tls_cert",
            reference.map_or_else(|| path(certificate), str::to_owned),
            run(args.tls_cert.is_some(), "tls_cert"),
        ));
    }

    if let Some(key) = &serving.tls_key {
        rows.push(Row::new(
            "tls_key",
            path(key),
            run(args.tls_key.is_some(), "tls_key"),
        ));
    }

    if !serving.hosts.is_empty() {
        rows.push(Row::new(
            "hosts",
            &serving.hosts,
            list(!args.hosts.is_empty(), "hosts"),
        ));
    }

    if let Some(file) = &serving.env_file {
        rows.push(Row::new(
            "env_file",
            path(file),
            run(args.env_file.is_some(), "env_file"),
        ));
    }

    if let Some(dir) = &serving.data_dir {
        rows.push(Row::new(
            "data_dir",
            path(dir),
            run(args.data_dir.is_some(), "data_dir"),
        ));
    }

    // Issue 1052: whether the application starts from a clean
    // environment, and the list every layer adds to.

    rows.push(Row::new(
        "clean_env",
        serving.start.clean,
        run(args.clean_env || args.no_clean_env, "clean_env"),
    ));

    if !serving.start.pass.is_empty() {
        rows.push(Row::new(
            "pass_env",
            &serving.start.pass,
            list(!args.pass_env.is_empty(), "pass_env"),
        ));
    }

    rows.push(Row::new("reload", serving.reload, reload));

    let paths = |paths: &[std::path::PathBuf]| -> Vec<String> {
        paths.iter().map(|dir| path(dir)).collect()
    };

    if !serving.reload_dirs.is_empty() {
        rows.push(Row::new(
            "reload_dirs",
            paths(&serving.reload_dirs),
            list(!args.reload_dir.is_empty(), "reload_dirs"),
        ));
    }

    if !serving.reload_include.is_empty() {
        rows.push(Row::new(
            "reload_include",
            &serving.reload_include,
            list(!args.reload_include.is_empty(), "reload_include"),
        ));
    }

    if !serving.reload_exclude.is_empty() {
        rows.push(Row::new(
            "reload_exclude",
            &serving.reload_exclude,
            list(!args.reload_exclude.is_empty(), "reload_exclude"),
        ));
    }

    rows.push(Row::new(
        "access_log",
        muru_config::FilterNames::from(serving.access_log.clone()),
        run(args.access_log.is_some(), "access_log"),
    ));

    if let Some(file) = &serving.access_log_file {
        rows.push(Row::new(
            "access_log_file",
            path(file),
            run(args.access_log_file.is_some(), "access_log_file"),
        ));
    }

    if !serving.access_log_exclude.is_empty() {
        rows.push(Row::new(
            "access_log_exclude",
            &serving.access_log_exclude,
            list(!args.access_log_exclude.is_empty(), "access_log_exclude"),
        ));
    }

    rows.push(Row::new(
        "access_log_query",
        serving.access_log_query.as_str(),
        run(args.access_log_query.is_some(), "access_log_query"),
    ));

    if let Some(dashboard) = &serving.dashboard {
        rows.push(Row::new(
            "dashboard",
            dashboard,
            run(args.dashboard.is_some(), "dashboard"),
        ));
    }

    rows.push(Row::new(
        "compression",
        serving.compression,
        run(args.no_compression, "compression"),
    ));
    rows.push(Row::new(
        "request_cpu",
        serving.request_cpu,
        run(args.no_request_cpu, "request_cpu"),
    ));
    rows.push(Row::new(
        "toolbar",
        serving.toolbar,
        run(args.toolbar || args.no_toolbar, "toolbar"),
    ));
    rows.push(Row::new(
        "timestamps",
        serving.timestamps,
        run(args.timestamps || args.no_timestamps, "timestamps"),
    ));

    // Section 13.17: the tunnel table, when a layer has one. It acts
    // only with --tunnel, which is no setting.

    if serving.tunnel != muru_config::RunTunnel::default() {
        rows.push(Row::new("tunnel", &serving.tunnel, run(false, "tunnel")));
    }

    let rows: Vec<Row> = rows.into_iter().flatten().collect();

    let mut notes = match source {
        Some(path) => vec![format!(
            "The project's settings are read from {}.",
            path.display()
        )],
        None => vec!["The project has no settings file.".to_owned()],
    };

    if single {
        notes.push("--single gives one process of one thread.".to_owned());
    }

    let mut trailer = other_tables_note(&other_tables(&layers.table, &top), source);

    if has(&layers.table, "serve") {
        trailer.push("The serve table is muructl serve's, and is not read here.".to_owned());
    }

    trailer.extend(unwrapt_note(resolved));
    trailer.extend(static_notes(resolved));
    trailer.extend(request_notes(resolved));
    trailer.extend(rewrite_notes(resolved));
    trailer.extend(class_notes(resolved));
    trailer.extend(resolved.filters.notes(&resolved.serving));
    trailer.extend(secret_notes(resolved));
    trailer.extend(cap_notes(args, resolved, false));
    trailer.extend(place_notes(resolved));
    trailer.extend(serving.start.not_applied());

    // Section 13.8: the instance this checkout's commands reach, which
    // the run does not read but its layer does say.

    if let Ok(Some((path, name))) = muru_config::local_instance(&resolved.project) {
        trailer.push(format!(
            "instance = {name:?} (from {}): the instance muructl's other commands in this \
             checkout reach, which a development run of it answers first where it can.",
            path.display()
        ));
    }

    // What the run's .env file sets, by name and never by value.

    if let Some(file) = &serving.env_file {
        trailer.push(env_file_note(
            file,
            &resolved.env_file_names,
            layers.table.get("env"),
        ));
    }

    Settings {
        notes,
        top,
        section: "run",
        rows,
        trailer,
    }
}

/// Where the instrumentation entries came from (section 6.15): those of
/// muru.local.toml, or of the serve file under `muructl serve`, come
/// before the project's, so the row names both when both give some.
fn instrumentation_source(resolved: &crate::Resolved, project: &str) -> String {
    let from_table = resolved.layers.table["instrumentation"]
        .as_array()
        .map_or(0, Vec::len);

    match (&resolved.instrumentation_from_local, from_table) {
        (Some(path), 0) => format!("[[instrumentation]] in {}", path.display()),
        (Some(path), _) if resolved.instrumentation.len() > from_table => {
            format!("[[instrumentation]] in {}, then {project}", path.display())
        }
        _ => project.to_owned(),
    }
}

/// The lines of the report for the static entries in force, when a
/// layer above the project's own table gave one (ADR 0108).
fn static_notes(resolved: &crate::Resolved) -> Vec<String> {
    resolved
        .statics
        .lines(&table_name(resolved.source.as_deref(), "static"))
}

/// The lines of the report for the project's rules for some of its
/// requests (section 4.6): each rule with what it is for and what it
/// sets, in the order written.
fn request_notes(resolved: &crate::Resolved) -> Vec<String> {
    resolved
        .request_rules
        .iter()
        .map(|rule| {
            format!(
                "requests {}: {}.",
                muru_controller::requests::name(rule),
                muru_controller::requests::settings_of(rule).join(", ")
            )
        })
        .collect()
}

/// The lines of the report for the project's rewrite rules (section
/// 4.23): each rule with what it does, in the order written.
fn rewrite_notes(resolved: &crate::Resolved) -> Vec<String> {
    resolved
        .rewrite_rules
        .iter()
        .map(|rule| format!("rewrite {}.", rule.describe()))
        .collect()
}

/// The lines of the report for the secrets the project names (issue
/// 1185): each with its variable and where its value comes from, never
/// the value, and one that has none as the error a start would give.
fn secret_notes(resolved: &crate::Resolved) -> Vec<String> {
    resolved
        .secret_lines
        .iter()
        .map(|line| match line {
            Ok(line) => format!("{line}."),
            Err(error) => format!("error: {error}."),
        })
        .collect()
}

/// The lines of the report for the client classes that apply to the
/// application (section 4.14): each class with what it matches on and
/// the level that defines it, in the order they are tried, then each
/// definition a level above replaced and each class a group or a rule
/// names that nothing defines.
fn class_notes(resolved: &crate::Resolved) -> Vec<String> {
    let mut notes: Vec<String> = resolved
        .classes
        .classes
        .iter()
        .zip(&resolved.classes.sources)
        .map(|((class, _), (_, by))| {
            format!(
                "client class {}: {} ({by}).",
                class.name,
                muru_controller::clients::describe(class)
            )
        })
        .collect();

    notes.extend(
        crate::class_report(resolved)
            .into_iter()
            .map(|line| format!("{line}.")),
    );
    notes
}

/// The lines of the report for the caps on what the application asks
/// for a request (section 4.6): each cap with what set it, and each
/// limit the project asks that a cap lowers.
fn cap_notes(args: &crate::RunArgs, resolved: &crate::Resolved, serve: bool) -> Vec<String> {
    use muru_controller::caps;

    let (node, from) = crate::request_caps(args, resolved);

    let stated: Vec<String> = caps::values(&node)
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            // The layer that set it, which for a serve is the option,
            // the variable or the table that did (issue 1262).

            let set = from[index].as_deref().unwrap_or(DEFAULT);

            format!(
                "{} {} ({set})",
                caps::KEYS[index].trim_start_matches("timeouts."),
                caps::text(index, value),
            )
        })
        .collect();

    let mut notes = vec![format!(
        "The caps on what the application asks for a request: {}.",
        stated.join(", ")
    )];

    notes.extend(
        crate::lowered_requests(args, resolved, serve)
            .into_iter()
            .map(|line| format!("{line}.")),
    );
    notes
}

/// The lines of the report naming each of the project's named places
/// (issue 1030): its directory, and the binding or the declaration it
/// came from.
fn place_notes(resolved: &crate::Resolved) -> Vec<String> {
    // Issue 1246: a template names the revision and none is known.

    let revision_unknown = resolved
        .revision_unknown
        .iter()
        .map(|line| format!("{}{}.", line[..1].to_uppercase(), &line[1..]));

    resolved
        .places
        .named
        .iter()
        .map(|(name, place)| {
            let bound = resolved.given.places.get(name);
            let from = bound.map_or("its default in [tool.muru.places]", |bound| {
                bound.origin.as_str()
            });

            // Issue 1170: a place written as a reference keeps it beside
            // the directory, so what it is anchored to stays in view.

            let declared = &resolved.layers.table["places"][name.as_str()];

            let written = bound
                .map(|bound| bound.value.as_str())
                .or_else(|| declared.as_str().or_else(|| declared["default"].as_str()));

            let anchor = written
                .filter(|text| muru_config::places::reference(text).is_some())
                .map(|text| format!("; as {text}"))
                .unwrap_or_default();

            format!("place {name} is {} ({from}{anchor}).", place.path.display())
        })
        .chain(resolved.places.vars.iter().map(|(name, value)| {
            // Issue 1042: each var, with the table or the option that
            // set it, or its declaration.

            let from = resolved
                .given
                .vars
                .get(name)
                .map_or("its value in [tool.muru.vars]", |set| set.origin.as_str());

            format!(
                "var {name} is {:?} ({from}).",
                resolved.places.var_shown(name, value)
            )
        }))
        .chain(revision_unknown)
        .collect()
}

/// The line of the report naming the unwrapt configuration the host finds
/// when `lazy_imports` is on (section 6.17): through `UNWRAPT_CONFIG` in
/// the release's environment or muructl's own, else in the project's
/// directory.
fn unwrapt_note(resolved: &crate::Resolved) -> Option<String> {
    if resolved.lazy_imports != Some(true) && resolved.import_report != Some(true) {
        return None;
    }

    let variable = match resolved.env.get("UNWRAPT_CONFIG") {
        Some(muru_config::EnvValue::Plain(value)) => Some(value.clone()),
        _ => std::env::var("UNWRAPT_CONFIG").ok(),
    };

    Some(
        match muru_config::find_unwrapt_config(&resolved.project, variable.as_deref()) {
            Some(path) => format!("unwrapt's configuration is read from {}.", path.display()),
            None if resolved.lazy_imports == Some(true) => {
                "No unwrapt configuration is found, so only each module's __lazy_modules__ \
                 is deferred."
                    .to_owned()
            }
            None => "No unwrapt configuration is found.".to_owned(),
        },
    )
}

/// The line of the report for the run's `.env` file: what it sets, and
/// which of those it takes from the project's `[tool.muru.env]`.
fn env_file_note(
    file: &std::path::Path,
    names: &[String],
    table: Option<&serde_json::Value>,
) -> String {
    let declared = |name: &str| table.and_then(|table| table.get(name)).is_some();
    let overrides: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| declared(name))
        .collect();

    let mut note = if names.is_empty() {
        format!("{} sets no variables.", file.display())
    } else {
        format!("{} sets {}.", file.display(), names.join(", "))
    };

    if !overrides.is_empty() {
        let _ = write!(note, " Over [tool.muru.env]: {}.", overrides.join(", "));
    }

    note
}

/// What `muructl serve` adds to the report: its own table's settings,
/// those of the application its layers set, and what it worked out.
pub struct Serve {
    /// Serve's own settings, each given or its default.
    pub rows: Vec<Row>,
    /// The layer that set one of the application's settings, if serve's
    /// table, the environment or a flag did.
    pub set: std::collections::BTreeMap<&'static str, String>,
    /// What serve worked out, as sentences.
    pub trailer: Vec<String>,
    /// The serve files read, each over the one before it, which the
    /// report says are read over the project's settings.
    pub files: Vec<std::path::PathBuf>,
}

/// `muructl serve --print-config`: the flags over the environment over
/// the serve file over the serve table of the project's settings over
/// the defaults.
pub fn for_serve(args: &crate::RunArgs, resolved: &crate::Resolved, serve: Serve) -> String {
    render(&serve_settings(args, resolved, serve))
}

/// Issue 1170: the paths of serve's table as the directories they name.
/// The data directory and the static directory are the project's when
/// relative, and a relative media or uploads part is the data
/// directory's.
fn serve_paths(mut rows: Vec<Row>, project: &std::path::Path) -> Vec<Row> {
    let text = |row: &Row| row.value.as_str().map(str::to_owned);

    for row in &mut rows {
        let Some(written) = text(row) else {
            continue;
        };

        if let "data_dir" | "static_dir" = row.key {
            row.value = shown(&written, project).into();
        }
    }

    let data = rows.iter().find(|row| row.key == "data_dir").and_then(text);

    if let Some(data) = data {
        for row in &mut rows {
            if let ("media_dir" | "uploads_dir", Some(written)) = (row.key, text(row)) {
                row.value = shown(&written, std::path::Path::new(&data)).into();
            }
        }
    }

    rows
}

/// The settings a `muructl serve` uses, each with where it came from.
pub fn serve_settings(args: &crate::RunArgs, resolved: &crate::Resolved, serve: Serve) -> Settings {
    let layers = &resolved.layers;
    let source = resolved.source.as_deref();
    let project = table_name(source, "");

    let app = |key: &'static str| -> String {
        if let Some(layer) = serve.set.get(key) {
            layer.clone()
        } else if has(&layers.table, key) {
            project.clone()
        } else {
            DEFAULT.to_owned()
        }
    };

    let mut top = vec![
        Row::new("entrypoint", &resolved.entrypoint, app("entrypoint")),
        Row::new("interface", resolved.interface.as_str(), app("interface")),
        Row::new("factory", resolved.factory.is_some(), app("factory")),
        Row::new("processes", resolved.processes, app("processes")),
        Row::new("threads", resolved.threads, app("threads")),
        Row::new("sync_threads", resolved.sync_threads, app("sync_threads")),
        Row::new("loop", resolved.event_loop, app("loop")),
        Row::new("concurrency", resolved.concurrency, app("concurrency")),
        Row::new("preload", resolved.preload, app("preload")),
    ];

    if let Some(hooks) = &resolved.hooks {
        top.push(Row::new("hooks", hooks, app("hooks")));
    }

    if !resolved.preload_modules.is_empty() {
        top.push(Row::new(
            "preload_modules",
            &resolved.preload_modules,
            app("preload_modules"),
        ));
    }

    // ADR 0108: the serve file's instrumentation entries come before
    // the project's, and its tracing, lazy_imports and import_report
    // take the place of the project's, so each row names the file that
    // set it.

    let from = |file: &Option<std::path::PathBuf>| {
        file.as_ref()
            .map_or_else(|| project.clone(), |path| path.display().to_string())
    };

    if !resolved.instrumentation.is_empty() {
        top.push(Row::new(
            "instrumentation",
            &resolved.instrumentation,
            instrumentation_source(resolved, &project),
        ));
    }

    if let Some(tracing) = &resolved.tracing {
        top.push(Row::new(
            "tracing",
            tracing,
            from(&resolved.tracing_from_local),
        ));
    }

    if let Some(middleware) = resolved.tracing_middleware {
        top.push(Row::new("tracing_middleware", middleware, project.clone()));
    }

    if let Some(lazy_imports) = resolved.lazy_imports {
        top.push(Row::new(
            "lazy_imports",
            lazy_imports,
            from(&resolved.lazy_imports_from_local),
        ));
    }

    if let Some(import_report) = resolved.import_report {
        top.push(Row::new(
            "import_report",
            import_report,
            from(&resolved.import_report_from_local),
        ));
    }

    if let Some(requests) = resolved.max_requests {
        top.push(Row::new("max_requests", requests, app("max_requests")));
    }

    if resolved.max_queued_requests > 0 {
        top.push(Row::new(
            "max_queued_requests",
            resolved.max_queued_requests,
            app("max_queued_requests"),
        ));
    }

    if let Some(us) = resolved.switch_interval_us {
        top.push(Row::new(
            "switch_interval",
            muru_config::format_switch_interval(us),
            app("switch_interval"),
        ));
    }

    if let Some(lifetime) = resolved.max_lifetime {
        top.push(Row::new(
            "max_lifetime",
            muru_config::format_duration(lifetime),
            app("max_lifetime"),
        ));
    }

    top.push(Row::new("max_surge", resolved.max_surge, app("max_surge")));
    top.push(Row::new(
        "max_unavailable",
        resolved.max_unavailable,
        app("max_unavailable"),
    ));

    let top: Vec<Row> = top.into_iter().flatten().collect();

    let mut notes = match source {
        Some(path) => vec![format!(
            "The project's settings are read from {}.",
            path.display()
        )],
        None => vec!["The project has no settings file.".to_owned()],
    };

    for (index, file) in serve.files.iter().enumerate() {
        notes.push(format!(
            "The settings of {} are read over {}.",
            file.display(),
            if index == 0 { "them" } else { "those" }
        ));
    }

    let mut trailer = other_tables_note(&other_tables(&layers.table, &top), source);

    if has(&layers.table, "run") {
        trailer.push("The run table is muructl run's, and is not read here.".to_owned());
    }

    trailer.extend(unwrapt_note(resolved));
    trailer.extend(static_notes(resolved));
    trailer.extend(request_notes(resolved));
    trailer.extend(rewrite_notes(resolved));
    trailer.extend(class_notes(resolved));
    trailer.extend(resolved.filters.notes(&resolved.serving));
    trailer.extend(secret_notes(resolved));
    trailer.extend(cap_notes(args, resolved, true));
    trailer.extend(place_notes(resolved));

    trailer.extend(serve.trailer);

    Settings {
        notes,
        top,
        section: "serve",
        rows: serve_paths(serve.rows, &resolved.project),
        trailer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_sets_a_key_it_gives_a_value() {
        let table = serde_json::json!({
            "threads": 3, "hooks": null, "hosts": [], "env": {}, "static": [{"path": "/s"}]
        });

        assert!(has(&table, "threads"));
        assert!(has(&table, "static"));

        for key in ["hooks", "hosts", "env", "processes"] {
            assert!(!has(&table, key), "{key}");
        }
    }

    #[test]
    fn settings_are_named_by_the_file_they_are_in() {
        let pyproject = std::path::Path::new("/app/pyproject.toml");
        let mounted = std::path::Path::new("/etc/shop/settings.toml");

        assert_eq!(
            table_name(Some(pyproject), ""),
            "[tool.muru] in /app/pyproject.toml"
        );
        assert_eq!(
            table_name(Some(pyproject), "run"),
            "[tool.muru.run] in /app/pyproject.toml"
        );
        assert_eq!(table_name(Some(mounted), ""), "/etc/shop/settings.toml");
        assert_eq!(
            table_name(Some(mounted), "serve"),
            "[serve] in /etc/shop/settings.toml"
        );
    }

    #[test]
    fn the_report_reads_as_the_projects_file_with_sources() {
        let top = [
            Row::new("entrypoint", "shop:application", "muru.toml").expect("a row"),
            Row::new("threads", 8, COMMAND_LINE).expect("a row"),
        ];
        let rows = [Row::new("hosts", ["a.test", "b.test"], DEFAULT).expect("a row")];
        let settings = Settings {
            notes: vec!["A note.".to_owned()],
            top: top.into(),
            section: "run",
            rows: rows.into(),
            trailer: vec!["After.".to_owned()],
        };
        let report = render(&settings);

        assert_eq!(
            report,
            "# The settings this muructl run would use, and where each came from.\n\
             # A note.\n\
             \n\
             entrypoint = \"shop:application\"    # muru.toml\n\
             threads = 8                        # command line\n\
             \n\
             [run]\n\
             hosts = [\"a.test\", \"b.test\"]    # default\n\
             \n\
             # After.\n"
        );
        report.parse::<toml::Table>().expect("valid TOML");

        // The same settings as lines of the effective configuration.

        assert_eq!(
            settings.layers("shop@r1"),
            [
                "shop@r1: entrypoint = shop:application (muru.toml)",
                "shop@r1: threads = 8 (command line)",
                "shop@r1: run.hosts = [\"a.test\", \"b.test\"] (default)",
            ]
        );
    }

    #[test]
    fn a_detour_marks_the_keys_of_a_listener_its_hosts_and_compression_as_not_used() {
        let rows = [
            Row::new("port", 8000, "[tool.muru.run] in pyproject.toml").expect("a row"),
            Row::new("https", true, "muru.local.toml").expect("a row"),
            Row::new("hosts", ["shop.test"], DEFAULT).expect("a row"),
            Row::new("compression", true, DEFAULT).expect("a row"),
            Row::new("reload", true, DEFAULT).expect("a row"),
            Row::new("toolbar", true, COMMAND_LINE).expect("a row"),
        ];
        let mut settings = Settings {
            notes: Vec::new(),
            top: Vec::new(),
            section: "run",
            rows: rows.into(),
            trailer: Vec::new(),
        };

        mark_not_used_by_a_detour(&mut settings);

        let sources: Vec<(&str, &str)> = settings
            .rows
            .iter()
            .map(|row| (row.key, row.source.as_str()))
            .collect();
        assert_eq!(
            sources,
            [
                (
                    "port",
                    "[tool.muru.run] in pyproject.toml; not used by a detour"
                ),
                ("https", "muru.local.toml; not used by a detour"),
                ("hosts", "default; not used by a detour"),
                ("compression", "default; not used by a detour"),
                ("reload", "default"),
                ("toolbar", "command line"),
            ]
        );
        assert!(settings.trailer[0].contains("not used"));
        render(&settings)
            .parse::<toml::Table>()
            .expect("valid TOML");
    }
}
