//! The MCP server for coding agents (design specification section 10.11,
//! ADR 0039): `muructl mcp serve` speaks the Model Context Protocol on
//! standard input and output. Each tool runs the matching muructl command
//! with --json against the same daemon, so what a tool returns is exactly
//! what the command prints, with the command's own checks and errors.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::Context as _;
use clap::{Args, Subcommand};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt as _};
use serde_json::{Value, json};

use crate::admin::SocketArgs;

include!(concat!(env!("OUT_DIR"), "/guide.rs"));

/// The mcp subcommands.
#[derive(Subcommand)]
pub enum McpCommand {
    /// Serve the Model Context Protocol on standard input and output, for
    /// a coding agent: tools that operate the daemon as muructl's
    /// commands do, and the user guide.
    Serve(ServeArgs),

    /// The skill a project carries for coding agents: print it, install or
    /// update it in the project, or check the project's copy.
    Skill {
        #[command(subcommand)]
        command: crate::skill::SkillCommand,
    },
}

/// What `mcp serve` takes.
#[derive(Args)]
pub struct ServeArgs {
    /// Start the daemon first when none answers, as `muructl up` does.
    #[arg(long)]
    up: bool,

    /// Offer only the tools that read; none that change anything.
    #[arg(long, conflicts_with = "allow")]
    read_only: bool,

    /// Offer only these of the tools that change things, by name; the
    /// tools that read are always offered.
    #[arg(long, value_delimiter = ',', value_name = "TOOL")]
    allow: Vec<String>,

    #[command(flatten)]
    socket: SocketArgs,

    /// The daemon's own files, for the daemon --up starts.
    #[command(flatten)]
    files: crate::admin::DaemonFileArgs,
}

/// Run an `mcp` subcommand.
pub async fn run(command: McpCommand) -> anyhow::Result<()> {
    match command {
        McpCommand::Serve(args) => serve(args).await,
        McpCommand::Skill { command } => crate::skill::run(command),
    }
}

/// Serve tools to the agent on standard input and output until it closes
/// them. Nothing else may write to standard output meanwhile: muructl's
/// own diagnostics go to standard error, and each command a tool runs has
/// its output captured.
async fn serve(args: ServeArgs) -> anyhow::Result<()> {
    let muructl = std::env::current_exe().context("finding the muructl executable")?;
    let all = specs();

    for name in &args.allow {
        anyhow::ensure!(
            all.iter().any(|spec| spec.changes && spec.name == name),
            "--allow names {name}, which is not a tool that changes anything; those are {}",
            all.iter()
                .filter(|spec| spec.changes)
                .map(|spec| spec.name)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let tools: Vec<Spec> = all
        .into_iter()
        .filter(|spec| {
            !spec.changes
                || (!args.read_only
                    && (args.allow.is_empty() || args.allow.iter().any(|name| name == spec.name)))
        })
        .collect();
    let server = Server {
        tools: Arc::new(tools),
        connect: Arc::new(connect_arguments(&args.socket)?),
        muructl,
        read_only: args.read_only,
        skill: crate::skill::status(std::path::Path::new(crate::skill::DEFAULT_DIR)),
    };

    // With --up, a daemon is started when none answers, its output kept
    // off standard output, which belongs to the protocol.

    if args.up && !server.answers().await {
        let started = tokio::process::Command::new(&server.muructl)
            .arg("up")
            .args(args.socket.location_arguments())
            .args(args.files.as_arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .status()
            .await
            .context("starting the daemon")?;
        anyhow::ensure!(started.success(), "the daemon did not start");
    }

    // One line on standard error, which the client keeps in its log for
    // the server, says what this server serves.

    let changing = server.tools.iter().filter(|spec| spec.changes).count();
    tracing::info!(
        "MCP server for {}: {} tools{}",
        args.socket.describe(),
        server.tools.len(),
        if server.read_only {
            ", read-only".to_owned()
        } else {
            format!(" ({} with --read-only)", server.tools.len() - changing)
        }
    );

    let service = server
        .serve(rmcp::transport::stdio())
        .await
        .context("starting the MCP session")?;
    service.waiting().await.context("serving the MCP session")?;
    Ok(())
}

/// Whether a log event is the MCP library's warning for an error the
/// server answered a request with, which carries the error in Rust's
/// debug form; the server logs each refusal itself, in a plain line.
pub fn is_refusal_echo(metadata: &tracing::Metadata<'_>) -> bool {
    metadata.target().starts_with("rmcp::service")
        && *metadata.level() == tracing::Level::WARN
        && metadata.fields().field("id").is_some()
        && metadata.fields().field("error").is_some()
}

/// The server: the tools it offers and how its commands reach the daemon.
#[derive(Clone)]
struct Server {
    tools: Arc<Vec<Spec>>,
    /// The socket and location options every command it runs is given.
    connect: Arc<Vec<String>>,
    muructl: PathBuf,
    read_only: bool,
    /// How the project's copy of the skill compared at start.
    skill: Value,
}

impl Server {
    /// Whether the daemon answers.
    async fn answers(&self) -> bool {
        tokio::process::Command::new(&self.muructl)
            .arg("status")
            .args(self.connect.iter())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }

    /// The options that reach the instance a tool call names in its
    /// `instance` argument (issue 868), or else the one the server was
    /// started for.
    fn connect_for(&self, arguments: &JsonObject) -> Vec<String> {
        match text(arguments, INSTANCE_ARGUMENT) {
            Some(instance) => vec!["--instance".to_owned(), instance],
            None => self.connect.to_vec(),
        }
    }

    /// Run a muructl command with --json, reaching the instance `connect`
    /// names, and turn what it printed into a tool result: the JSON on
    /// success, the error's sentence on failure.
    async fn command(&self, mut command: Vec<String>, connect: &[String]) -> CallToolResult {
        command.push("--json".to_owned());
        command.extend(connect.iter().cloned());

        let output = match tokio::process::Command::new(&self.muructl)
            .args(&command)
            .stdin(Stdio::null())
            .output()
            .await
        {
            Ok(output) => output,
            Err(error) => return failure(format!("running muructl: {error}")),
        };
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_owned();

        if output.status.success() {
            return CallToolResult::success(vec![ContentBlock::text(printed)]);
        }

        // A failure prints {"error": ...}; anything else (clap refusing
        // the arguments, say) is on standard error.

        let message = serde_json::from_str::<Value>(&printed)
            .ok()
            .and_then(|answer| answer["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&output.stderr).trim().to_owned());
        failure(message)
    }

    /// Run a muructl command about this machine rather than the instance
    /// the server reaches, with --json and none of the socket options.
    /// An exit status of 1 that printed its JSON, as `instance list
    /// --orphans` does when there are orphans, is an answer.
    async fn local_command(&self, mut command: Vec<String>) -> CallToolResult {
        command.push("--json".to_owned());

        let output = match tokio::process::Command::new(&self.muructl)
            .args(&command)
            .stdin(Stdio::null())
            .output()
            .await
        {
            Ok(output) => output,
            Err(error) => return failure(format!("running muructl: {error}")),
        };
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let answer = serde_json::from_str::<Value>(&printed).ok();

        match answer {
            Some(answer) if answer.get("error").is_none() => {
                CallToolResult::success(vec![ContentBlock::text(printed)])
            }
            Some(answer) => failure(answer["error"].as_str().unwrap_or_default().to_owned()),
            None => failure(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
        }
    }

    /// The run_command tool. A secret input given as a value is refused,
    /// so a secret never passes through the agent; the command's output
    /// comes back with its exit status, as an error when that is not 0.
    async fn run_command(&self, arguments: &JsonObject) -> CallToolResult {
        let command = match (specs()
            .into_iter()
            .find(|spec| spec.name == "run_command")
            .expect("the run_command tool")
            .command)(arguments)
        {
            Ok(command) => command,
            Err(message) => return failure(message),
        };

        let given = match pairs(arguments, "inputs") {
            Ok(given) => given,
            Err(message) => return failure(message),
        };

        if !given.is_empty() {
            let listed = self
                .command(
                    words(&["command", "list", &command[2]]),
                    &self.connect_for(arguments),
                )
                .await;
            let declared = listed
                .content
                .first()
                .and_then(|block| block.as_text())
                .and_then(|text| serde_json::from_str::<Value>(&text.text).ok());

            let secret = declared.as_ref().and_then(|declared| {
                let inputs = declared["commands"]
                    .as_array()?
                    .iter()
                    .find(|listed| listed["name"] == command[3])?["inputs"]
                    .as_array()?
                    .clone();
                given.iter().find_map(|(name, _)| {
                    inputs
                        .iter()
                        .any(|input| input["name"] == *name && input["secret"] == true)
                        .then(|| name.clone())
                })
            });

            if let Some(name) = secret {
                return failure(format!(
                    "the input {name} is secret: give it in secret_inputs as STORE/KEY, an entry \
                     of one of the daemon's secret stores, so its value never passes through here"
                ));
            }
        }

        let mut command = command;
        command.push("--json".to_owned());
        command.extend(self.connect_for(arguments));

        let output = match tokio::process::Command::new(&self.muructl)
            .args(&command)
            .stdin(Stdio::null())
            .output()
            .await
        {
            Ok(output) => output,
            Err(error) => return failure(format!("running muructl: {error}")),
        };

        command_result(
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
        )
    }

    /// Why a tool by this name is not offered: left out by --read-only or
    /// --allow, or not a tool at all.
    fn refusal(&self, name: &str) -> String {
        if !specs().iter().any(|spec| spec.name == name) {
            return "no tool by that name".to_owned();
        }

        if self.read_only {
            "the server is read-only".to_owned()
        } else {
            "--allow leaves it out".to_owned()
        }
    }

    /// The instructions the initialize response carries: what Muru's
    /// objects are, so the agent picks the right tool.
    fn instructions(&self) -> String {
        let mut text = String::from(INSTRUCTIONS);

        if self.read_only {
            text.push_str("\n\nThis server is read-only: it offers no tool that changes anything.");
        }

        // Which instance the tools reach, settled when the server started.

        match self.connect.iter().position(|word| word == "--instance") {
            Some(at) => text.push_str(&format!(
                "\n\nThe tools reach the instance {} unless a call names another in its \
                 instance argument.",
                self.connect.get(at + 1).map_or("", String::as_str)
            )),
            None => text.push_str(
                "\n\nThe tools reach the instance discovery finds, a development run of the \
                 project or the default daemon, unless a call names another in its instance \
                 argument.",
            ),
        }

        text.push_str(
            " `instances` lists every instance on the machine; a call's instance is the NAME it \
             shows, the start of the instance's ID, its label or its application.",
        );

        // A project whose skill is missing or older than this muructl's
        // hears about it once, with the command that fixes it.

        if self.skill["state"] != "current" {
            text.push_str("\n\nThe Muru skill: ");
            text.push_str(&crate::skill::describe(&self.skill));
            text.push('.');
        }

        text
    }
}

/// What the agent is told when the session starts.
const INSTRUCTIONS: &str = "\
Muru serves Python web applications (WSGI and ASGI) behind its own edge. \
These tools operate the Muru daemon on this machine through muructl, and \
each returns the --json output of the muructl command it names.

An application is a name with routes; a release is one immutable \
deployment of the application's source with its settings, named \
app@release (shop@r3). Traffic goes to one release at a time, or is split \
between two by a rollout. Only the daemon's reconciler acts: a tool \
records what is wanted and the reconciler makes it so.

- deploy creates a release from a source directory and, once its workers \
are ready, moves traffic to it; the previous release drains. deploy with \
hold starts the release without moving traffic.
- promote moves traffic to a release now; rollback restores the previous \
release; drain takes a release out of traffic and stops it.
- rollout canary shifts traffic to a release step by step, each step judged \
by gates against the release that serves.
- apply makes a declarative file (muru.deploy.toml) the desired state; deploy adds \
one release. apply with hold starts the releases it adds without moving \
traffic. The muructl render command writes such a file for a release from \
a source directory and deploy's settings, without the daemon.
- An overlay is a named, temporary change to routes or settings.
- commands lists what an application declares it can run with a release \
(migrations, data fixes, checks); run_command runs one by name, with its \
inputs, and returns its output and exit status.

After a deploy, check the release's state and the events. When something \
fails, read the release's logs, then debug stacks for what the workers are \
doing. The docs tool returns pages of the user guide.";

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("muru", env!("CARGO_PKG_VERSION")).with_title("Muru"),
            )
            .with_instructions(self.instructions())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: self.tools.iter().map(Spec::tool).collect(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(spec) = self.tools.iter().find(|spec| spec.name == request.name) else {
            tracing::warn!(
                "refused a call to {}: {}",
                request.name,
                self.refusal(&request.name)
            );
            return Err(ErrorData::invalid_params(
                format!("no tool named {}", request.name),
                None,
            ));
        };
        let arguments = request.arguments.unwrap_or_default();

        let result = match spec.name {
            "docs" => docs(&arguments),
            "skill_status" => skill_status(),
            "run_command" => self.run_command(&arguments).await,
            "instances" => match (spec.command)(&arguments) {
                Ok(command) => self.local_command(command).await,
                Err(message) => failure(message),
            },
            "doctor" => match (spec.command)(&arguments) {
                // Doctor reads the daemon's files, which it finds from
                // the daemon's locations and not from a socket, and a
                // failed check is an answer with exit status 1.
                Ok(mut command) => {
                    command.extend(locations_of(&self.connect_for(&arguments)));
                    self.local_command(command).await
                }
                Err(message) => failure(message),
            },
            _ => match (spec.command)(&arguments) {
                Ok(command) => {
                    let result = self.command(command, &self.connect_for(&arguments)).await;
                    finish(spec.name, &arguments, result)
                }
                Err(message) => failure(message),
            },
        };

        Ok(result.into())
    }
}

/// The options that find a daemon's files, from those that reach its
/// admin socket: a socket is in its daemon's run directory, which is
/// what `--socket` becomes, and a daemon that runs says where the rest
/// of its files are.
fn locations_of(connect: &[String]) -> Vec<String> {
    match connect {
        [option, socket] if option == "--socket" => {
            let run_dir = std::path::Path::new(socket)
                .parent()
                .map(|directory| directory.display().to_string())
                .unwrap_or_default();
            vec!["--run-dir".to_owned(), run_dir]
        }
        other => other.to_vec(),
    }
}

/// The argument of every tool that reaches an instance that names the
/// instance, as `--instance` takes it.
const INSTANCE_ARGUMENT: &str = "instance";

/// The tools that work on this machine or on nothing, and so reach no
/// instance and take no instance argument.
const LOCAL_TOOLS: [&str; 3] = ["docs", "skill_status", "instances"];

/// A tool: what the agent sees, and the muructl command it runs.
struct Spec {
    name: &'static str,
    description: &'static str,
    /// Whether it changes anything; --read-only and --allow leave these
    /// out.
    changes: bool,
    /// Its arguments' JSON Schema properties, and which are required.
    properties: Value,
    required: &'static [&'static str],
    /// The command line it runs, without --json and the socket options.
    command: fn(&JsonObject) -> Result<Vec<String>, String>,
}

impl Spec {
    /// The tool as the protocol lists it, with its input schema and
    /// whether it reads or changes things.
    fn tool(&self) -> Tool {
        let mut schema = JsonObject::new();
        let mut properties = self.properties.clone();

        if !LOCAL_TOOLS.contains(&self.name)
            && let Some(properties) = properties.as_object_mut()
        {
            properties.insert(
                INSTANCE_ARGUMENT.to_owned(),
                json!({
                    "type": "string",
                    "description": "The instance to reach instead of the server's own: its NAME as instances shows it, the start of its ID, its label or its application",
                }),
            );
        }

        schema.insert("type".to_owned(), json!("object"));
        schema.insert("properties".to_owned(), properties);

        if !self.required.is_empty() {
            schema.insert("required".to_owned(), json!(self.required));
        }

        schema.insert("additionalProperties".to_owned(), json!(false));

        let annotations = ToolAnnotations::new()
            .read_only(!self.changes)
            .destructive(self.changes)
            .idempotent(!self.changes)
            .open_world(false);
        Tool::new(self.name, self.description, Arc::new(schema)).with_annotations(annotations)
    }
}

/// A failed tool call, with the sentence the agent reads.
fn failure(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

/// An argument as text, if given.
fn text(arguments: &JsonObject, key: &str) -> Option<String> {
    match arguments.get(key)? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// An argument that must be given, as text.
fn needed(arguments: &JsonObject, key: &str) -> Result<String, String> {
    text(arguments, key).ok_or_else(|| format!("{key} is required"))
}

/// A boolean argument, false when absent.
fn flag(arguments: &JsonObject, key: &str) -> bool {
    arguments.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// An option and its value, when the argument is given.
fn option(arguments: &JsonObject, key: &str, name: &str) -> Vec<String> {
    text(arguments, key)
        .map(|value| vec![name.to_owned(), value])
        .unwrap_or_default()
}

/// An argument that is an object of strings, as name and value pairs.
fn pairs(arguments: &JsonObject, key: &str) -> Result<Vec<(String, String)>, String> {
    let Some(value) = arguments.get(key) else {
        return Ok(Vec::new());
    };
    let Some(object) = value.as_object() else {
        return Err(format!("{key} is an object of names and values"));
    };

    object
        .iter()
        .map(|(name, value)| match value {
            Value::String(text) => Ok((name.clone(), text.clone())),
            Value::Number(number) => Ok((name.clone(), number.to_string())),
            Value::Bool(flag) => Ok((name.clone(), flag.to_string())),
            _ => Err(format!("{key}.{name} is not a string")),
        })
        .collect()
}

/// Words, all owned.
/// The options of a tool that names logs the way `muructl logs` commands do.
fn log_target_flags(arguments: &JsonObject) -> Vec<String> {
    let mut flags = Vec::new();

    if flag(arguments, "access") {
        flags.push("--access".to_owned());
    }

    flags.extend(option(arguments, "host", "--host"));

    if flag(arguments, "all") {
        flags.push("--all".to_owned());
    }

    flags
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// After a command: a release's output becomes an array of its lines, and
/// metrics keep only the names asked for, so a result stays small.
fn finish(name: &str, arguments: &JsonObject, result: CallToolResult) -> CallToolResult {
    if result.is_error == Some(true) {
        return result;
    }

    let Some(printed) = result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.clone())
    else {
        return result;
    };

    let lines = || {
        Value::Array(
            printed
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str(line).unwrap_or_else(|_| json!(line)))
                .collect(),
        )
    };

    let value = match name {
        "logs" | "service_logs" => lines(),
        "command_run" if arguments.contains_key("output") => lines(),
        "metrics" => {
            let Ok(mut answer) = serde_json::from_str::<Value>(&printed) else {
                return result;
            };
            let prefix = text(arguments, "prefix").unwrap_or_default();

            if let Some(samples) = answer["samples"].as_array_mut() {
                samples.retain(|sample| {
                    sample["name"]
                        .as_str()
                        .is_some_and(|name| name.starts_with(&prefix))
                });
            }

            answer
        }
        _ => return result,
    };

    CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or(printed),
    )])
}

/// How many lines of a command's output a tool result keeps, the last.
const COMMAND_OUTPUT_LINES: usize = 500;

/// A command's JSON lines as one result: its output, standard error lines
/// marked, the last lines only when there are many, then how it ended, a
/// tool error unless it succeeded. A refusal (`{"error": ...}`) is the
/// error's sentence.
fn command_result(printed: &str, stderr: &str) -> CallToolResult {
    let messages: Vec<Value> = printed
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();

    // A detached run answers with its id alone.

    if let Some(started) = messages.first().filter(|first| first["detached"] == true) {
        let answer = json!({
            "release": started["release"],
            "run": started["run"],
            "detached": true,
            "message": started["message"],
        });
        return CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&answer).unwrap_or_default(),
        )]);
    }

    let Some(last) = messages.last().filter(|last| last["finished"] == true) else {
        let message = serde_json::from_str::<Value>(printed.trim())
            .ok()
            .and_then(|answer| answer["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| stderr.trim().to_owned());
        return failure(message);
    };

    let lines: Vec<String> = messages
        .iter()
        .filter(|message| message["finished"] != true)
        .map(|message| {
            let line = message["line"].as_str().unwrap_or_default();

            if message["stderr"] == true {
                format!("stderr: {line}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    let omitted = lines.len().saturating_sub(COMMAND_OUTPUT_LINES);
    let ok = last["ok"] == true;

    let mut answer = json!({
        "release": last["release"],
        "output": lines[omitted..],
        "exit_code": last["exit_code"].as_i64().unwrap_or(0),
        "ok": ok,
        "message": last["message"],
    });

    if omitted > 0 {
        answer["omitted_lines"] = json!(omitted);
    }

    let text = vec![ContentBlock::text(
        serde_json::to_string_pretty(&answer).unwrap_or_default(),
    )];

    if ok {
        CallToolResult::success(text)
    } else {
        CallToolResult::error(text)
    }
}

/// The skill_status tool: how the project's copy of the skill compares
/// with this muructl's now, as `muructl mcp skill status --json` prints it.
fn skill_status() -> CallToolResult {
    let report = crate::skill::status(std::path::Path::new(crate::skill::DEFAULT_DIR));
    CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    )])
}

/// The docs tool: the guide's pages by name, or one page's text.
fn docs(arguments: &JsonObject) -> CallToolResult {
    let Some(wanted) = text(arguments, "page") else {
        let names: Vec<&str> = PAGES.iter().map(|(name, _)| *name).collect();
        return CallToolResult::success(vec![ContentBlock::text(names.join("\n"))]);
    };
    let wanted = wanted.trim_end_matches(".md");

    match PAGES
        .iter()
        .find(|(name, _)| *name == wanted || name.ends_with(&format!("/{wanted}")))
    {
        Some((_, page)) => CallToolResult::success(vec![ContentBlock::text(*page)]),
        None => failure(format!(
            "no page named {wanted}; call docs without a page for the list"
        )),
    }
}

/// The options every command the server runs is given: those it was
/// started with, or the instance a variable or the checkout's
/// muru.local.toml names, settled once at start so every tool reaches it
/// (section 10.11).
fn connect_arguments(socket: &crate::admin::SocketArgs) -> anyhow::Result<Vec<String>> {
    let given = socket.as_arguments();

    if !given.is_empty() {
        return Ok(given);
    }

    Ok(match socket.named()? {
        Some(name) => vec!["--instance".to_owned(), name],
        None => Vec::new(),
    })
}

/// Every tool, in the order the agent sees them: few and shaped like
/// tasks rather than one per API call, since an agent's client puts
/// every description into its context.
fn specs() -> Vec<Spec> {
    vec![
        Spec {
            name: "status",
            description: "The daemon's status: version, listeners, applications and releases. Fails when no daemon answers.",
            changes: false,
            properties: json!({}),
            required: &[],
            command: |_| Ok(words(&["status"])),
        },
        Spec {
            name: "processes",
            description: "The instance's processes as a tree: the daemon or the run, the edge, each release's host, log relay and workers, managed servers and running commands, each with its pid, user, uptime, CPU, memory and, for a worker, its requests per second, busy slots and p95 over the last second.",
            changes: false,
            properties: json!({
                "app": {"type": "string", "description": "One application only, or one release as app@release"},
                "all": {"type": "boolean", "description": "Also the processes Muru did not start, such as those a worker ran"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["status", "--processes"]);

                if let Some(app) = text(arguments, "app") {
                    command.extend(["--app".to_owned(), app]);
                }

                if arguments.get("all").and_then(serde_json::Value::as_bool) == Some(true) {
                    command.push("--all".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "instances",
            description: "The Muru instances on this machine, from every daemon, development run and serve the instance registry knows, each with its state (running, detached or stale), listeners, dashboard and where it works from; with orphans, also the Muru processes no live instance accounts for, such as what an agent's earlier run left behind.",
            changes: false,
            properties: json!({
                "orphans": {"type": "boolean", "description": "Also the processes no running or detached instance accounts for"},
                "label": {"type": "string", "description": "Only the instances with this label"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["instance", "list"]);

                if arguments
                    .get("orphans")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                {
                    command.push("--orphans".to_owned());
                }

                if let Some(label) = text(arguments, "label") {
                    command.extend(["--label".to_owned(), label]);
                }

                Ok(command)
            },
        },
        Spec {
            name: "doctor",
            description: "Check Muru itself, not the application: every socket and file of the daemon's installation with what it is for, who owns it and its condition, and checks of one part against another (the registry, locks, paths, store, releases, edge, versions and disk), each failure with the command that puts it right. With part store, the state store's integrity, schema version, table counts and rules; with part timeline, the last events, daemon log lines and process starts in order. Changes nothing and works with no daemon running. Run it before reporting a problem with Muru.",
            changes: false,
            properties: json!({
                "part": {"type": "string", "enum": ["installation", "store", "timeline"], "description": "What to check; the installation when left out"},
                "limit": {"type": "integer", "description": "For timeline: how many entries, the latest (default 50)"},
            }),
            required: &[],
            command: |arguments| match text(arguments, "part").as_deref() {
                None | Some("installation") => Ok(words(&["doctor"])),
                Some("store") => Ok(words(&["doctor", "store"])),
                Some("timeline") => {
                    let mut command = words(&["doctor", "timeline"]);

                    if let Some(limit) = arguments.get("limit").and_then(Value::as_u64) {
                        command.extend(["--limit".to_owned(), limit.to_string()]);
                    }

                    Ok(command)
                }
                Some(other) => Err(format!("no doctor part {other}")),
            },
        },
        Spec {
            name: "urls",
            description: "Every URL the application can be reached at, best first, each with how it was chosen: a development run's from its listeners and --host names, an application on a daemon's from its routes, virtual hosts and listeners, leaving out names that reach another machine. Opens nothing.",
            changes: false,
            properties: json!({
                "app": {"type": "string", "description": "An application on the daemon; the project's, or the development run's, when left out"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["open", "--list"]);

                if let Some(app) = text(arguments, "app") {
                    command.push(app);
                }

                Ok(command)
            },
        },
        Spec {
            name: "list",
            description: "List one kind of object: apps, releases (of one app, or all), hosts, routes, upstreams, rollouts (of one app, or all) or overlays.",
            changes: false,
            properties: json!({
                "what": {"type": "string", "enum": ["apps", "releases", "hosts", "routes", "upstreams", "rollouts", "overlays"]},
                "app": {"type": "string", "description": "For releases and rollouts: one application only"},
            }),
            required: &["what"],
            command: |arguments| {
                let app: Vec<String> = text(arguments, "app").into_iter().collect();

                Ok(match needed(arguments, "what")?.as_str() {
                    "apps" => words(&["app", "list"]),
                    "releases" => [words(&["release", "list"]), app].concat(),
                    "hosts" => words(&["host", "list"]),
                    "routes" => words(&["route", "list"]),
                    "upstreams" => words(&["upstream", "list"]),
                    "rollouts" => [words(&["rollout", "status"]), app].concat(),
                    "overlays" => words(&["overlay", "list"]),
                    other => return Err(format!("cannot list {other}")),
                })
            },
        },
        Spec {
            name: "release",
            description: "One release in full: its state and message, source, settings, mounts and worker groups, whether it serves, and its places and vars with the value a start resolves for each now and where each came from.",
            changes: false,
            properties: json!({"release": {"type": "string", "description": "app@release, such as shop@r3"}}),
            required: &["release"],
            command: |arguments| {
                Ok([
                    words(&["release", "show"]),
                    vec![needed(arguments, "release")?],
                ]
                .concat())
            },
        },
        Spec {
            name: "app_settings",
            description: "The release settings an application gives every release deployed from now: variables, secrets by reference, worker counts, recycling, the host's timeouts and the memory policy.",
            changes: false,
            properties: json!({"app": {"type": "string"}}),
            required: &["app"],
            command: |arguments| {
                Ok([words(&["app", "show"]), vec![needed(arguments, "app")?]].concat())
            },
        },
        Spec {
            name: "commands",
            description: "The commands an application declares (migrations, data fixes, checks and the like), with their inputs, which are required or secret, and how each last ran.",
            changes: false,
            properties: json!({"target": {"type": "string", "description": "app, or app@release; the current release when only the app is named"}}),
            required: &["target"],
            command: |arguments| {
                Ok([
                    words(&["command", "list"]),
                    vec![needed(arguments, "target")?],
                ]
                .concat())
            },
        },
        Spec {
            name: "conditions",
            description: "The named conditions over Muru's signals (error rates, request shares, latency, queues, scaling, memory, upstream health): each one's state, firing, resolved or unknown, and since when; with name, one condition's terms and each one's figure now, or why it is unknown.",
            changes: false,
            properties: json!({"name": {"type": "string", "description": "One condition, for its terms' figures"}}),
            required: &[],
            command: |arguments| match text(arguments, "name") {
                Some(name) => Ok([words(&["condition", "show"]), vec![name]].concat()),
                None => Ok(words(&["condition", "list"])),
            },
        },
        Spec {
            name: "command_runs",
            description: "The runs the daemon keeps of an application's commands, or of one command, those under way first: each run's id, command, release, trigger (manual, schedule or a gate), start, and how it ended.",
            changes: false,
            properties: json!({
                "app": {"type": "string", "description": "The application"},
                "name": {"type": "string", "description": "Only this command's runs; exec for one-off commands"},
            }),
            required: &["app"],
            command: |arguments| {
                let mut command = words(&["command", "runs"]);
                command.push(needed(arguments, "app")?);
                command.extend(text(arguments, "name"));
                Ok(command)
            },
        },
        Spec {
            name: "command_run",
            description: "One run of a command by its id: who started it and how, and how it ended or that it is under way; with output, the last lines of its output.",
            changes: false,
            properties: json!({
                "run": {"type": "integer", "description": "The run's id"},
                "output": {"type": "integer", "description": "How many of the last lines of its output to give instead (at most 1000)"},
            }),
            required: &["run"],
            command: |arguments| {
                let run = arguments
                    .get("run")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "give the run's id".to_owned())?
                    .to_string();

                match arguments.get("output").and_then(Value::as_u64) {
                    Some(lines) => Ok([
                        words(&["command", "logs"]),
                        vec![run, "--lines".to_owned(), lines.min(1000).to_string()],
                    ]
                    .concat()),
                    None => Ok([words(&["command", "status"]), vec![run]].concat()),
                }
            },
        },
        Spec {
            name: "log_files",
            description: "Each log file with its size, its archives and the total, and whether its release or host no longer exists.",
            changes: false,
            properties: json!({}),
            required: &[],
            command: |_| Ok(words(&["logs", "list"])),
        },
        Spec {
            name: "cache",
            description: "What the user cache and the daemon's re-creatable data take: each runtime library by version and interpreter tag, the certificates, uv's build cache, downloaded Pythons, and what uses each.",
            changes: false,
            properties: json!({}),
            required: &[],
            command: |_| Ok(words(&["cache", "list"])),
        },
        Spec {
            name: "events",
            description: "The daemon's events in order (deploys, state changes, rollouts, worker faults): the newest 200, or with after the first 200 after a sequence number.",
            changes: false,
            properties: json!({
                "after": {"type": "integer", "description": "The first events after this sequence number instead of the newest; 0 for the oldest kept"},
                "last": {"type": "integer", "description": "How many events (default 200): the newest, or the first after after"},
                "type": {"type": "string", "description": "Only events whose type matches this pattern, such as worker.*"},
                "app": {"type": "string", "description": "Only events about this app, or app@release"},
                "level": {"type": "string", "description": "Only events of this level or a more serious one: info, notice, warning or error"},
                "since": {"type": "string", "description": "Only events no older than this, such as 30m or 2d"},
            }),
            required: &[],
            command: |arguments| {
                Ok([
                    words(&["events"]),
                    option(arguments, "after", "--after"),
                    option(arguments, "last", "--lines"),
                    option(arguments, "type", "--type"),
                    option(arguments, "app", "--app"),
                    option(arguments, "level", "--level"),
                    option(arguments, "since", "--since"),
                ]
                .concat())
            },
        },
        Spec {
            name: "logs",
            description: "Recent lines of a release's output (prints, logging, tracebacks), or of the access log, as an array.",
            changes: false,
            properties: json!({
                "target": {"type": "string", "description": "app, or app@release; the current release when only the app is named"},
                "lines": {"type": "integer", "description": "How many recent lines (default 100, at most 1000)"},
                "access": {"type": "boolean", "description": "The access log instead of the release's output"},
            }),
            required: &[],
            command: |arguments| {
                let lines = arguments
                    .get("lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .min(1000);
                let mut command = words(&["logs"]);
                command.extend(text(arguments, "target"));
                command.extend(["--lines".to_owned(), lines.to_string()]);

                if flag(arguments, "access") {
                    command.push("--access".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "services",
            description: "The services the daemon keeps running (commands beside the applications, such as a cache or a queue worker): each one's state, instances, restarts and command, or with name one service in full, with each instance's state and last exits.",
            changes: false,
            properties: json!({
                "name": {"type": "string", "description": "One service; every service when left out"},
            }),
            required: &[],
            command: |arguments| {
                Ok(match text(arguments, "name") {
                    Some(name) => [words(&["service", "status"]), vec![name]].concat(),
                    None => words(&["service", "list"]),
                })
            },
        },
        Spec {
            name: "service_logs",
            description: "Recent lines of a service's log, the output of its instances, as an array.",
            changes: false,
            properties: json!({
                "name": {"type": "string"},
                "lines": {"type": "integer", "description": "How many recent lines (default 100, at most 1000)"},
            }),
            required: &["name"],
            command: |arguments| {
                let lines = arguments
                    .get("lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .min(1000);

                Ok([
                    words(&["service", "logs"]),
                    vec![
                        needed(arguments, "name")?,
                        "--lines".to_owned(),
                        lines.to_string(),
                    ],
                ]
                .concat())
            },
        },
        Spec {
            name: "debug",
            description: "Look into a release's workers: status (pid, uptime, requests, memory), stacks (each thread's Python stack and the request it serves), tasks (asyncio), memory, or inspect (interpreter, modules, and every environment variable's name, with values only for Muru's own, the interpreter's and the release's); or request, a development run's record of one request by the ID in its X-Request-ID header (timing, routing, response, headers with secrets masked, connection).",
            changes: false,
            properties: json!({
                "what": {"type": "string", "enum": ["status", "stacks", "tasks", "memory", "inspect", "request"]},
                "target": {"type": "string", "description": "app, or app@release; not for request"},
                "worker": {"type": "string", "description": "One worker: its index within its group, as GROUP/N outside the default group"},
                "request_id": {"type": "string", "description": "For request: the request's ID, as X-Request-ID gives it"},
            }),
            required: &["what"],
            command: |arguments| {
                let what = needed(arguments, "what")?;

                if what == "request" {
                    return Ok([
                        words(&["debug", "request"]),
                        vec![needed(arguments, "request_id")?],
                    ]
                    .concat());
                }

                if !["status", "stacks", "tasks", "memory", "inspect"].contains(&what.as_str()) {
                    return Err(format!("cannot debug {what}"));
                }

                Ok([
                    words(&["debug"]),
                    vec![what, needed(arguments, "target")?],
                    option(arguments, "worker", "--worker"),
                ]
                .concat())
            },
        },
        Spec {
            name: "imports",
            description: "The import report of a release's load, as muructl debug imports gives it: what each import cost and which entry point paid for it, advice on what to defer or load before the fork written as the configuration to add (__lazy_modules__, [tool.unwrapt.lazy_modules] or preload_modules), the deferrals the load used anyway, and each module the workers have loaded since the fork, by how many of them. The release needs import_report on; muructl check --imports gives the same for one load. Read the code at each import statement before suggesting a change.",
            changes: false,
            properties: json!({
                "target": {"type": "string", "description": "app, or app@release; the one application of muructl run when left out"},
                "worker": {"type": "string", "description": "A worker's own report, when it loaded the application itself: its index within its group, as GROUP/N outside the default group"},
                "load_target": {"type": "string", "description": "Only the imports made while one target loaded: hooks, entrypoint, mount:NAME, module:NAME, or none for those outside any"},
                "top": {"type": "integer", "description": "The most rows of each table (default 20)"},
                "min_ms": {"type": "number", "description": "Only rows that took at least this many milliseconds"},
                "package": {"type": "string", "description": "Only modules and importers under this top-level package"},
                "module": {"type": "string", "description": "The chain of imports that brought this module in"},
                "all": {"type": "boolean", "description": "Every row of the imports table, not only those there is something to do about"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["debug", "imports"]);
                command.extend(text(arguments, "target"));
                command.extend(option(arguments, "worker", "--worker"));
                command.extend(option(arguments, "load_target", "--target"));
                command.extend(option(arguments, "package", "--package"));
                command.extend(option(arguments, "module", "--module"));

                if flag(arguments, "all") {
                    command.push("--all".to_owned());
                }

                if let Some(top) = arguments.get("top").and_then(Value::as_u64) {
                    command.extend(["--top".to_owned(), top.to_string()]);
                }

                if let Some(min_ms) = arguments.get("min_ms").and_then(Value::as_f64) {
                    command.extend(["--min-ms".to_owned(), min_ms.to_string()]);
                }

                Ok(command)
            },
        },
        Spec {
            name: "scale_status",
            description: "Each worker group's scaling policy, workers, signals, last decision and churn for a release.",
            changes: false,
            properties: json!({"target": {"type": "string", "description": "app, or app@release"}}),
            required: &["target"],
            command: |arguments| {
                Ok([
                    words(&["scale", "status"]),
                    vec![needed(arguments, "target")?],
                ]
                .concat())
            },
        },
        Spec {
            name: "deployment",
            description: "What the daemon serves, its desired state, as TOML (show, with effective for what active overlays change), or compare a file or directory of TOML files with it (diff).",
            changes: false,
            properties: json!({
                "action": {"type": "string", "enum": ["show", "diff"]},
                "deployment": {"type": "string", "description": "For show: one deployment only, as its files would state it"},
                "app": {"type": "string", "description": "For show: one application only"},
                "effective": {"type": "boolean", "description": "For show: as the active overlays leave it"},
                "file": {"type": "string", "description": "For diff: the file or directory"},
            }),
            required: &["action"],
            command: |arguments| match needed(arguments, "action")?.as_str() {
                "show" => {
                    let mut command = words(&["deployment", "show"]);
                    command.extend(text(arguments, "deployment"));

                    if let Some(app) = text(arguments, "app") {
                        command.extend(["--app".to_owned(), app]);
                    }

                    if flag(arguments, "effective") {
                        command.push("--effective".to_owned());
                    }

                    Ok(command)
                }
                "diff" => Ok([
                    words(&["deployment", "diff", "--file"]),
                    vec![needed(arguments, "file")?],
                ]
                .concat()),
                other => Err(format!("no deployment action {other}")),
            },
        },
        Spec {
            name: "metrics",
            description: "The node's metrics as samples (name, type, labels, value), optionally only those whose name starts with a prefix such as muru_requests.",
            changes: false,
            properties: json!({"prefix": {"type": "string"}}),
            required: &[],
            command: |_| Ok(words(&["metrics"])),
        },
        Spec {
            name: "websockets",
            description: "The WebSockets open now: counts by endpoint, or each one with list, and with detail too the threads of its worker that run synchronous code for it.",
            changes: false,
            properties: json!({
                "app": {"type": "string"},
                "list": {"type": "boolean"},
                "detail": {"type": "boolean"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["websockets"]);
                command.extend(text(arguments, "app"));

                if flag(arguments, "list") {
                    command.push("--list".to_owned());

                    if flag(arguments, "detail") {
                        command.push("--detail".to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "requests",
            description: "The requests in flight now: counts by worker group of those queued, holding a thread or on an event loop, with the oldest of each, or each request with list, and with detail too what its worker says of it: its thread, how far its application is and what it waits for.",
            changes: false,
            properties: json!({
                "app": {"type": "string"},
                "list": {"type": "boolean"},
                "detail": {"type": "boolean"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["requests"]);
                command.extend(text(arguments, "app"));

                if flag(arguments, "list") {
                    command.push("--list".to_owned());

                    if flag(arguments, "detail") {
                        command.push("--detail".to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "filters",
            description: "The request filters that are defined, which the access log's lists and the stream of finished requests choose requests by: what each matches, where it is defined, what names it, and the names that nothing defines.",
            changes: false,
            properties: json!({
                "app": {"type": "string"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["filters"]);
                command.extend(text(arguments, "app"));
                Ok(command)
            },
        },
        Spec {
            name: "detours",
            description: "The daemon's detours, development runs it routes to as releases of an application while they run: list them. The preview tool gives a link to one's preview.",
            changes: false,
            properties: json!({
                "action": {"type": "string", "enum": ["list"]},
            }),
            required: &["action"],
            command: |arguments| match needed(arguments, "action")?.as_str() {
                "list" => Ok(words(&["detour", "list"])),
                other => Err(format!("{other:?} is not list")),
            },
        },
        Spec {
            name: "preview",
            description: "Preview a release before it takes traffic, a detour or any release the daemon routes to (the serving one, one a traffic policy names, one deployed with --hold): a one-time entry link, valid for a minute unless valid_for says longer, which a browser follows to get the preview cookie, with the Muru-Preview header value (header) for a client that sends headers instead. The header value holds the release's preview secret: give it only to what should see the release.",
            changes: false,
            properties: json!({
                "target": {"type": "string", "description": "The release as APP@RELEASE, an application (its open detour, else its one held release), or a detour by its release, label, tag or the start of its ID; the project's application, or the one detour open, when left out"},
                "host": {"type": "string", "description": "One of the application's hosts, in place of its best address"},
                "name": {"type": "string", "description": "The name to build the link from, one of the names or patterns of a host that routes the application, as for a host whose names are all wildcards"},
                "valid_for": {"type": "string", "description": "How long the link can be used for, once, such as 10m; at most 1h"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["preview", "--print"]);

                if let Some(target) = text(arguments, "target") {
                    command.push(target);
                }

                if let Some(host) = text(arguments, "host") {
                    command.extend(["--host".to_owned(), host]);
                }

                if let Some(name) = text(arguments, "name") {
                    command.extend(["--name".to_owned(), name]);
                }

                if let Some(valid_for) = text(arguments, "valid_for") {
                    command.extend(["--valid-for".to_owned(), valid_for]);
                }

                Ok(command)
            },
        },
        Spec {
            name: "detour_traffic",
            description: "Change what a detour takes: preview (only browsers with its preview cookie), all (every request for its application), share=N (N percent of its clients) or class=NAME (a client class the daemon defines), until changed or, with for, for that long, when it goes back to preview on its own. Anything but preview is an overlay the detour owns, which ends with it.",
            changes: true,
            properties: json!({
                "detour": {"type": "string", "description": "The detour, by its release, application, label, tag or the start of its ID; the project's application's, or the one open, when left out"},
                "traffic": {"type": "string", "description": "preview, all, share=N or class=NAME"},
                "for": {"type": "string", "description": "How long the choice lasts before the detour takes preview again, such as 10m; until changed when left out. Not with preview"},
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Client URL paths such as [\"/app/api\"] the detour takes requests under alone, in place of those it has; left as they are when left out"},
                "all_paths": {"type": "boolean", "description": "Take requests under every path again"},
            }),
            required: &["traffic"],
            command: |arguments| {
                let mut command = words(&["detour", "traffic"]);

                if let Some(detour) = text(arguments, "detour") {
                    command.push(detour);
                }

                command.push(needed(arguments, "traffic")?);

                if let Some(duration) = text(arguments, "for") {
                    command.extend(["--for".to_owned(), duration]);
                }

                if let Some(paths) = arguments.get("paths").and_then(Value::as_array) {
                    for path in paths.iter().filter_map(Value::as_str) {
                        command.extend(["--path".to_owned(), path.to_owned()]);
                    }
                }

                if flag(arguments, "all_paths") {
                    command.push("--all-paths".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "overlay_preview",
            description: "What activating an overlay now would change, without activating it.",
            changes: false,
            properties: json!({"name": {"type": "string"}}),
            required: &["name"],
            command: |arguments| {
                Ok([
                    words(&["overlay", "preview"]),
                    vec![needed(arguments, "name")?],
                ]
                .concat())
            },
        },
        Spec {
            name: "docs",
            description: "The Muru user guide: without a page, the list of pages (tutorials, howto, how-it-works, reference); with one, its Markdown.",
            changes: false,
            properties: json!({"page": {"type": "string", "description": "A page name from the list, such as howto/deploy"}}),
            required: &[],
            command: |_| Ok(Vec::new()),
        },
        Spec {
            name: "skill_status",
            description: "Whether the project's Muru skill (.claude/skills/muru/SKILL.md) matches this muructl's: current, missing, out_of_date, edited (local changes) or edited_out_of_date; `muructl mcp skill install` writes or updates it, and replaces an edited copy only with --force.",
            changes: false,
            properties: json!({}),
            required: &[],
            command: |_| Ok(Vec::new()),
        },
        Spec {
            name: "deploy",
            description: "Create a release of an application from a source directory and, once ready, move traffic to it; hold starts it without moving traffic. Waits for the release unless wait is false. dry_run reports what the deploy would do, with where each setting would come from, without deploying.",
            changes: true,
            properties: json!({
                "app": {"type": "string"},
                "source": {"type": "string", "description": "The source directory (default: the server's current directory)"},
                "entrypoint": {"type": "string", "description": "module:callable, else from the source's [tool.muru] table"},
                "python": {"type": "string", "description": "An interpreter path or a version such as 3.13"},
                "hold": {"type": "boolean"},
                "wait": {"type": "boolean", "description": "Wait until the release is ready or failed (default true)"},
                "dry_run": {"type": "boolean"},
            }),
            required: &["app"],
            command: |arguments| {
                let mut command = words(&["deploy"]);
                command.push(needed(arguments, "app")?);
                command.extend(text(arguments, "source"));
                command.extend(option(arguments, "entrypoint", "--entrypoint"));
                command.extend(option(arguments, "python", "--python"));

                if flag(arguments, "hold") {
                    command.push("--hold".to_owned());
                }

                if arguments.get("wait").and_then(Value::as_bool) == Some(false) {
                    command.push("--no-wait".to_owned());
                }

                if flag(arguments, "dry_run") {
                    command.push("--dry-run".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "set_app_settings",
            description: "Set release settings on an application, which every release deployed from now takes over the source's [tool.muru] and under a deploy's own flags: env (variables), secrets (NAME to STORE:KEY, or STORE:KEY:file), processes, threads, sync_threads, loop (asyncio or uvloop), concurrency, switch_interval, max_requests, max_lifetime, max_surge, max_unavailable, timeouts (NAME to a duration: soft, hard, hard_drain_grace, shutdown, websocket_drain_grace, exit_grace, loop_stall, gil_stall, start) and memory (KEY to a value). replace removes the others first. No running release changes; the application is created when it does not exist.",
            changes: true,
            properties: json!({
                "app": {"type": "string"},
                "env": {"type": "object", "additionalProperties": {"type": "string"}},
                "secrets": {"type": "object", "additionalProperties": {"type": "string"}, "description": "NAME to STORE:KEY, or STORE:KEY:file"},
                "processes": {"type": "integer"},
                "threads": {"type": "integer"},
                "sync_threads": {"type": "integer"},
                "loop": {"type": "string", "enum": muru_config::EventLoop::ALL, "description": "The event loop of ASGI and gRPC applications; uvloop must be installed in the project's environment"},
                "concurrency": {"type": "integer"},
                "switch_interval": {"type": "string", "description": "A duration such as 2ms"},
                "max_requests": {"type": "integer"},
                "max_lifetime": {"type": "string", "description": "A duration such as 1h"},
                "max_surge": {"type": "integer", "description": "Workers a group may run over its count while workers are swapped"},
                "max_unavailable": {"type": "integer", "description": "Workers a group may run under its count while workers are swapped"},
                "timeouts": {"type": "object", "additionalProperties": {"type": "string"}},
                "memory": {"type": "object", "additionalProperties": {"type": "string"}},
                "replace": {"type": "boolean"},
            }),
            required: &["app"],
            command: |arguments| {
                let mut command = words(&["app", "set"]);
                command.push(needed(arguments, "app")?);

                for (key, name) in [
                    ("processes", "--processes"),
                    ("threads", "--threads"),
                    ("sync_threads", "--sync-threads"),
                    ("loop", "--loop"),
                    ("concurrency", "--concurrency"),
                    ("switch_interval", "--switch-interval"),
                    ("max_requests", "--max-requests"),
                    ("max_lifetime", "--max-lifetime"),
                    ("max_surge", "--max-surge"),
                    ("max_unavailable", "--max-unavailable"),
                ] {
                    command.extend(option(arguments, key, name));
                }

                for (key, name) in [
                    ("env", "--env"),
                    ("secrets", "--secret"),
                    ("timeouts", "--timeout"),
                    ("memory", "--memory"),
                ] {
                    for (setting, value) in pairs(arguments, key)? {
                        command.push(name.to_owned());
                        command.push(format!("{setting}={value}"));
                    }
                }

                if flag(arguments, "replace") {
                    command.push("--replace".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "unset_app_settings",
            description: "Remove release settings from an application by key (processes, threads, sync_threads, loop, concurrency, switch_interval, max_requests, max_lifetime, max_surge, max_unavailable, timeouts.KEY, memory.KEY, env.NAME, or env for every variable), or every one with all. No running release changes.",
            changes: true,
            properties: json!({
                "app": {"type": "string"},
                "keys": {"type": "array", "items": {"type": "string"}},
                "all": {"type": "boolean"},
            }),
            required: &["app"],
            command: |arguments| {
                let mut command = words(&["app", "unset"]);
                command.push(needed(arguments, "app")?);

                for key in arguments
                    .get("keys")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let key = key.as_str().ok_or("keys are strings")?;
                    command.push(key.to_owned());
                }

                if flag(arguments, "all") {
                    command.push("--all".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "promote",
            description: "Move all of an application's traffic to a release now, and drain the one that served.",
            changes: true,
            properties: json!({"release": {"type": "string", "description": "app@release"}}),
            required: &["release"],
            command: |arguments| {
                Ok([
                    words(&["rollout", "bluegreen"]),
                    vec![needed(arguments, "release")?],
                ]
                .concat())
            },
        },
        Spec {
            name: "rollback",
            description: "Restore traffic to an application's previous release.",
            changes: true,
            properties: json!({"app": {"type": "string"}}),
            required: &["app"],
            command: |arguments| {
                Ok([words(&["rollback"]), vec![needed(arguments, "app")?]].concat())
            },
        },
        Spec {
            name: "drain",
            description: "Take a release out of traffic and stop its workers once their requests finish.",
            changes: true,
            properties: json!({"release": {"type": "string", "description": "app@release"}}),
            required: &["release"],
            command: |arguments| {
                Ok([words(&["drain"]), vec![needed(arguments, "release")?]].concat())
            },
        },
        Spec {
            name: "rollout",
            description: "Start a canary rollout of a release (steps as percentages, each held then judged by gates), or pause, resume, promote or abort an application's rollout.",
            changes: true,
            properties: json!({
                "action": {"type": "string", "enum": ["canary", "pause", "resume", "promote", "abort"]},
                "release": {"type": "string", "description": "For canary: the candidate, app@release"},
                "app": {"type": "string", "description": "For the other actions"},
                "steps": {"type": "array", "items": {"type": "integer"}, "description": "For canary: percentages, such as [10, 50]"},
                "hold": {"type": "string", "description": "For canary: how long each step holds, such as 2m"},
            }),
            required: &["action"],
            command: |arguments| {
                let action = needed(arguments, "action")?;

                if action != "canary" {
                    return Ok(
                        [words(&["rollout"]), vec![action, needed(arguments, "app")?]].concat(),
                    );
                }

                let mut command = [
                    words(&["rollout", "canary"]),
                    vec![needed(arguments, "release")?],
                ]
                .concat();

                if let Some(steps) = arguments.get("steps").and_then(Value::as_array) {
                    let steps: Vec<String> = steps.iter().map(Value::to_string).collect();
                    command.extend(["--steps".to_owned(), steps.join(",")]);
                }

                command.extend(option(arguments, "hold", "--hold"));
                Ok(command)
            },
        },
        Spec {
            name: "scale",
            description: "Pin a worker group to a count of workers, or unpin it so the autoscaler decides again.",
            changes: true,
            properties: json!({
                "target": {"type": "string", "description": "app, or app@release"},
                "group": {"type": "string", "description": "The worker group (default: default)"},
                "processes": {"type": "integer"},
                "unpin": {"type": "boolean"},
            }),
            required: &["target"],
            command: |arguments| {
                let mut command = [words(&["scale"]), vec![needed(arguments, "target")?]].concat();
                command.extend(option(arguments, "group", "--group"));
                command.extend(option(arguments, "processes", "--processes"));

                if flag(arguments, "unpin") {
                    command.push("--unpin".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "run_command",
            description: "Run a command the application declares, with its inputs, and return its output and exit status; or, with detach, start it and return its run id at once, for a long run followed with command_run. Give a secret input in secret_inputs as STORE/KEY, an entry of one of the daemon's secret stores, never as a value.",
            changes: true,
            properties: json!({
                "target": {"type": "string", "description": "app, or app@release; the current release when only the app is named"},
                "name": {"type": "string", "description": "The command, as the commands tool lists it"},
                "inputs": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Input values by name"},
                "secret_inputs": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Secret inputs by name, each as STORE/KEY"},
                "detach": {"type": "boolean", "description": "Start the run and return its id without waiting; it runs on under the daemon"},
            }),
            required: &["target", "name"],
            command: |arguments| {
                let mut command = words(&["command", "run"]);
                command.push(needed(arguments, "target")?);
                command.push(needed(arguments, "name")?);

                if flag(arguments, "detach") {
                    command.push("--detach".to_owned());
                }

                for (key, option) in [("inputs", "--input"), ("secret_inputs", "--secret-input")] {
                    for (name, value) in pairs(arguments, key)? {
                        command.push(option.to_owned());
                        command.push(format!("{name}={value}"));
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "stop_command_run",
            description: "Stop a run of a command that is under way, as at its timeout: SIGTERM to its session, and SIGKILL ten seconds later.",
            changes: true,
            properties: json!({"run": {"type": "integer", "description": "The run's id"}}),
            required: &["run"],
            command: |arguments| {
                let run = arguments
                    .get("run")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "give the run's id".to_owned())?;
                Ok([words(&["command", "stop"]), vec![run.to_string()]].concat())
            },
        },
        Spec {
            name: "restart",
            description: "Replace a release's worker (by its index within its group, as GROUP/N outside the default group) with a fresh one, gracefully or at once with force; or every worker in turn with all, or every worker of one worker group with group, which the release's host carries out under the group's max_surge and max_unavailable and which waits until it has finished unless no_wait is given; cancel ends such a restart, leaving the workers not yet replaced. For a managed HTTP server release, all restarts its instances one at a time and index restarts one of them.",
            changes: true,
            properties: json!({
                "target": {"type": "string", "description": "app, or app@release"},
                "worker": {"type": "string", "description": "Its index within its group, as GROUP/N outside the default group"},
                "all": {"type": "boolean"},
                "group": {"type": "string", "description": "Every worker of this worker group"},
                "cancel": {"type": "boolean", "description": "End a restart of every worker that is under way"},
                "index": {"type": "integer", "description": "One instance of a managed HTTP server release"},
                "no_wait": {"type": "boolean"},
                "force": {"type": "boolean"},
            }),
            required: &["target"],
            command: |arguments| {
                let mut command =
                    [words(&["restart"]), vec![needed(arguments, "target")?]].concat();
                command.extend(option(arguments, "worker", "--worker"));
                command.extend(option(arguments, "group", "--group"));

                if let Some(index) = arguments.get("index").and_then(Value::as_u64) {
                    command.extend(["--index".to_owned(), index.to_string()]);
                }

                for (key, name) in [
                    ("all", "--all"),
                    ("cancel", "--cancel"),
                    ("no_wait", "--no-wait"),
                    ("force", "--force"),
                ] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "service",
            description: "Start, stop or restart a service that is already defined, whole or one instance by index. A service stopped whole stays stopped until it is started; a restart with rolling takes the instances one at a time. A service is defined in an applied file, not here.",
            changes: true,
            properties: json!({
                "action": {"type": "string", "enum": ["start", "stop", "restart"]},
                "name": {"type": "string"},
                "index": {"type": "integer", "description": "One instance; every instance when left out"},
                "rolling": {"type": "boolean", "description": "For restart: one instance at a time, each ready before the next"},
            }),
            required: &["action", "name"],
            command: |arguments| {
                let action = needed(arguments, "action")?;

                if !["start", "stop", "restart"].contains(&action.as_str()) {
                    return Err(format!("{action:?} is not start, stop or restart"));
                }

                let mut command = vec!["service".to_owned(), action.clone()];
                command.push(needed(arguments, "name")?);

                if let Some(index) = arguments.get("index").and_then(Value::as_u64) {
                    command.extend(["--index".to_owned(), index.to_string()]);
                }

                if action == "restart" && flag(arguments, "rolling") {
                    command.push("--rolling".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "overlay",
            description: "Activate an overlay (until ended, or for a duration), end it, or promote its changes into the base configuration.",
            changes: true,
            properties: json!({
                "action": {"type": "string", "enum": ["activate", "end", "promote"]},
                "name": {"type": "string"},
                "for": {"type": "string", "description": "For activate: end it after this long, such as 2h"},
            }),
            required: &["action", "name"],
            command: |arguments| {
                let mut command = [
                    words(&["overlay"]),
                    vec![needed(arguments, "action")?, needed(arguments, "name")?],
                ]
                .concat();
                command.extend(option(arguments, "for", "--for"));
                Ok(command)
            },
        },
        Spec {
            name: "maintenance",
            description: "Serve the maintenance page at the edge for an application, or for every route of a virtual host (on), or serve it as usual again (off). Give app or host.",
            changes: true,
            properties: json!({
                "app": {"type": "string"},
                "host": {"type": "string", "description": "A virtual host, instead of an application"},
                "on": {"type": "boolean"},
            }),
            required: &["on"],
            command: |arguments| {
                let state = if flag(arguments, "on") { "on" } else { "off" };

                let target = match (text(arguments, "app"), text(arguments, "host")) {
                    (Some(app), None) => vec![app],
                    (None, Some(host)) => vec!["--host".to_owned(), host],
                    _ => return Err("give one of app and host".to_owned()),
                };

                Ok([words(&["maintenance", state]), target].concat())
            },
        },
        Spec {
            name: "apply",
            description: "Make a declarative TOML file, or a directory of them, the desired state; dry_run reports what would change without changing it. hold starts the releases the apply adds without moving traffic. Waits for those releases unless wait is false.",
            changes: true,
            properties: json!({
                "file": {"type": "string"},
                "dry_run": {"type": "boolean"},
                "hold": {"type": "boolean"},
                "wait": {"type": "boolean", "description": "Wait until the releases the apply adds are ready or failed (default true)"},
            }),
            required: &["file"],
            command: |arguments| {
                let mut command = [
                    words(&["apply", "--file"]),
                    vec![needed(arguments, "file")?],
                ]
                .concat();

                if flag(arguments, "dry_run") {
                    command.push("--dry-run".to_owned());
                }

                if flag(arguments, "hold") {
                    command.push("--hold".to_owned());
                }

                if arguments.get("wait").and_then(Value::as_bool) == Some(false) {
                    command.push("--no-wait".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "log_level",
            description: "Set Python logger levels in a release's workers (as NAME=LEVEL, root as =LEVEL), for a duration or until reset.",
            changes: true,
            properties: json!({
                "target": {"type": "string", "description": "app, or app@release"},
                "levels": {"type": "array", "items": {"type": "string"}, "description": "Such as [\"myapp=DEBUG\"]"},
                "for": {"type": "string", "description": "Revert after this long, such as 10m"},
                "reset": {"type": "boolean"},
            }),
            required: &["target"],
            command: |arguments| {
                let mut command = [
                    words(&["logging", "level"]),
                    vec![needed(arguments, "target")?],
                ]
                .concat();

                if let Some(levels) = arguments.get("levels").and_then(Value::as_array) {
                    command.extend(levels.iter().filter_map(Value::as_str).map(str::to_owned));
                }

                command.extend(option(arguments, "for", "--for"));

                if flag(arguments, "reset") {
                    command.push("--reset".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "truncate_logs",
            description: "Cut a live log down to its newest bytes, at a line boundary; keep of 0 empties it. Refused unless yes is true; log_files shows what there is to cut.",
            changes: true,
            properties: json!({
                "target": {"type": "string", "description": "One release's log, as app@release"},
                "access": {"type": "boolean", "description": "The access log"},
                "host": {"type": "string", "description": "The file a virtual host names for its records"},
                "all": {"type": "boolean", "description": "Every log"},
                "keep": {"type": "string", "description": "How much to keep, as a size such as 100MB; 0 for none"},
                "yes": {"type": "boolean", "description": "Confirm the cut; without it the command refuses"},
            }),
            required: &["keep"],
            command: |arguments| {
                let mut command = words(&["logs", "truncate"]);
                command.extend(text(arguments, "target"));
                command.extend(log_target_flags(arguments));
                command.extend(option(arguments, "keep", "--keep"));

                if flag(arguments, "yes") {
                    command.push("--yes".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "rotate_logs",
            description: "Rotate logs now, on the daemon's policy: all of them with content unless one is named. Refused when rotation is external.",
            changes: true,
            properties: json!({
                "target": {"type": "string", "description": "One release's log, as app@release"},
                "access": {"type": "boolean", "description": "The access log"},
                "host": {"type": "string", "description": "The file a virtual host names for its records"},
                "all": {"type": "boolean", "description": "Every log"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["logs", "rotate"]);
                command.extend(text(arguments, "target"));
                command.extend(log_target_flags(arguments));
                Ok(command)
            },
        },
        Spec {
            name: "prune_logs",
            description: "Remove log archives by keep (per log) or older_than, and with orphaned the logs and archives of what no longer exists. dry_run lists what would go; anything else is refused unless yes is true.",
            changes: true,
            properties: json!({
                "keep": {"type": "integer", "description": "How many of the newest archives to keep per log"},
                "older_than": {"type": "string", "description": "Remove archives older than this, as a duration such as 30d"},
                "orphaned": {"type": "boolean", "description": "Also remove the logs and archives of what no longer exists"},
                "dry_run": {"type": "boolean"},
                "yes": {"type": "boolean", "description": "Confirm the removal; without it only dry_run succeeds"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["logs", "prune"]);
                command.extend(option(arguments, "keep", "--keep"));
                command.extend(option(arguments, "older_than", "--older-than"));

                for (key, name) in [
                    ("orphaned", "--orphaned"),
                    ("dry_run", "--dry-run"),
                    ("yes", "--yes"),
                ] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "prune_releases",
            description: "Remove old releases, of app or of all applications, keeping the keep newest that have not failed. Never takes the serving or rollback release, a running one or one a route or rollout uses. dry_run lists what would go; anything else is refused unless yes is true.",
            changes: true,
            properties: json!({
                "app": {"type": "string", "description": "The application; every application when not given"},
                "keep": {"type": "integer", "description": "How many of the newest releases that have not failed to keep"},
                "force": {"type": "boolean", "description": "Also take releases applied files declare"},
                "keep_logs": {"type": "boolean", "description": "Leave the logs of what is removed"},
                "dry_run": {"type": "boolean"},
                "yes": {"type": "boolean", "description": "Confirm the removal; without it only dry_run succeeds"},
            }),
            required: &["keep"],
            command: |arguments| {
                let mut command = words(&["release", "prune"]);
                command.extend(
                    arguments
                        .get("app")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                );
                command.extend(option(arguments, "keep", "--keep"));

                for (key, name) in [
                    ("force", "--force"),
                    ("keep_logs", "--keep-logs"),
                    ("dry_run", "--dry-run"),
                    ("yes", "--yes"),
                ] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "remove_release",
            description: "Remove one release, as app@release, with its environment, bytecode and logs. Refused for the serving or rollback release, a running one or one a route or rollout uses, and for one applied files declare unless force is true. dry_run says what would go; anything else is refused unless yes is true.",
            changes: true,
            properties: json!({
                "release": {"type": "string", "description": "The release, as app@release"},
                "keep_logs": {"type": "boolean", "description": "Leave its log and archives"},
                "force": {"type": "boolean", "description": "Remove it although applied files declare it; the next apply of those files creates it again"},
                "dry_run": {"type": "boolean"},
                "yes": {"type": "boolean", "description": "Confirm the removal; without it only dry_run succeeds"},
            }),
            required: &["release"],
            command: |arguments| {
                let mut command = words(&["release", "remove"]);
                command.extend(
                    arguments
                        .get("release")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                );

                for (key, name) in [
                    ("keep_logs", "--keep-logs"),
                    ("force", "--force"),
                    ("dry_run", "--dry-run"),
                    ("yes", "--yes"),
                ] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "remove_app",
            description: "Remove an application: drain whatever runs and remove every release with its environment, bytecode and logs. Refused while a route sends it traffic. dry_run says what would go; anything else is refused unless yes is true.",
            changes: true,
            properties: json!({
                "app": {"type": "string"},
                "dry_run": {"type": "boolean"},
                "yes": {"type": "boolean", "description": "Confirm the removal; without it only dry_run succeeds"},
            }),
            required: &["app"],
            command: |arguments| {
                let mut command = words(&["app", "remove"]);
                command.extend(
                    arguments
                        .get("app")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                );

                for (key, name) in [("dry_run", "--dry-run"), ("yes", "--yes")] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "prune_cache",
            description: "Remove what is stale from the cache areas: runtime libraries of other versions, or of the version or tag named, and downloaded Pythons no release uses. With uv and the daemon's area, the daemon also cleans its uv caches. dry_run lists what would go; anything else is refused unless yes is true.",
            changes: true,
            properties: json!({
                "area": {"type": "string", "enum": ["user", "daemon"]},
                "version": {"type": "string"},
                "tag": {"type": "string"},
                "uv": {"type": "string", "enum": ["packages", "all"], "description": "Also clean the daemon's uv caches: of the packages no kept release was built with, or all of each"},
                "dry_run": {"type": "boolean"},
                "yes": {"type": "boolean", "description": "Confirm the removal; without it only dry_run succeeds"},
            }),
            required: &[],
            command: |arguments| {
                let mut command = words(&["cache", "prune"]);
                command.extend(
                    arguments
                        .get("area")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                );
                command.extend(option(arguments, "version", "--version"));
                command.extend(option(arguments, "tag", "--tag"));

                if let Some(what) = arguments.get("uv").and_then(Value::as_str) {
                    command.push(format!("--uv={what}"));
                }

                for (key, name) in [("dry_run", "--dry-run"), ("yes", "--yes")] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "clear_cache",
            description: "Remove everything in a cache area that is not in use, which is re-created on demand; a runtime library is fetched again, which needs the network or a wheel directory. dry_run lists what would go; anything else is refused unless yes is true.",
            changes: true,
            properties: json!({
                "area": {"type": "string", "enum": ["user", "daemon"]},
                "dry_run": {"type": "boolean"},
                "yes": {"type": "boolean", "description": "Confirm the removal; without it only dry_run succeeds"},
            }),
            required: &["area"],
            command: |arguments| {
                let mut command = words(&["cache", "clear"]);
                command.extend(
                    arguments
                        .get("area")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                );

                for (key, name) in [("dry_run", "--dry-run"), ("yes", "--yes")] {
                    if flag(arguments, key) {
                        command.push(name.to_owned());
                    }
                }

                Ok(command)
            },
        },
        Spec {
            name: "reopen_logs",
            description: "Reopen every log file by name, after something outside Muru has renamed them; workers also runs each worker's on_reopen_logs hook.",
            changes: true,
            properties: json!({"workers": {"type": "boolean"}}),
            required: &[],
            command: |arguments| {
                let mut command = words(&["logs", "reopen"]);

                if flag(arguments, "workers") {
                    command.push("--workers".to_owned());
                }

                Ok(command)
            },
        },
        Spec {
            name: "reload_config",
            description: "Re-read the daemon's configuration file and apply what changed.",
            changes: true,
            properties: json!({}),
            required: &[],
            command: |_| Ok(words(&["daemon", "reload"])),
        },
        Spec {
            name: "daemon_config",
            description: "The daemon's own configuration file, the node's settings such as listeners and limits, which is not what it serves: show it as written (full for every setting with its default and where each value came from), or check it as the daemon checks it at a start or reload.",
            changes: false,
            properties: json!({
                "action": {"type": "string", "enum": ["show", "check"]},
                "full": {"type": "boolean", "description": "For show: every setting, with the default of each the file leaves out"},
            }),
            required: &["action"],
            command: |arguments| match needed(arguments, "action")?.as_str() {
                "show" => {
                    let mut command = words(&["daemon", "config", "show"]);

                    if flag(arguments, "full") {
                        command.push("--full".to_owned());
                    }

                    Ok(command)
                }
                "check" => Ok(words(&["daemon", "config", "check"])),
                other => Err(format!("no daemon_config action {other}")),
            },
        },
        Spec {
            name: "set_daemon_config",
            description: "Set one key of the daemon's own configuration file by its dotted path, such as limits.max_body_size or daemon.detours, or take the key out when no value is given. The result is checked before the file is written, and the daemon reloads it. A setting read only at start (the answer's stale lists them) takes effect at a restart, which restart asks for: the daemon re-executes in place, and what it serves keeps serving.",
            changes: true,
            properties: json!({
                "key": {"type": "string", "description": "TABLE.KEY"},
                "value": {"description": "The value: a string, number, boolean or array. Leave out to take the key out of the file."},
                "restart": {"type": "boolean", "description": "Restart the daemon in place when the change needs it"},
            }),
            required: &["key"],
            command: |arguments| {
                let key = needed(arguments, "key")?;

                let mut command = match arguments.get("value") {
                    None | Some(Value::Null) => {
                        vec![
                            "daemon".to_owned(),
                            "config".to_owned(),
                            "unset".to_owned(),
                            key,
                        ]
                    }
                    Some(Value::String(value)) => [
                        words(&["daemon", "config", "set"]),
                        vec![key, value.clone()],
                    ]
                    .concat(),
                    Some(value) => [
                        words(&["daemon", "config", "set"]),
                        vec![key, value.to_string()],
                    ]
                    .concat(),
                };

                if flag(arguments, "restart") {
                    command.push("--restart".to_owned());
                }

                Ok(command)
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{PAGES, specs};

    /// The command line a tool's arguments become.
    fn command(name: &str, arguments: serde_json::Value) -> Result<Vec<String>, String> {
        let specs = specs();
        let spec = specs.iter().find(|spec| spec.name == name).expect("a tool");
        (spec.command)(arguments.as_object().expect("an object"))
    }

    #[test]
    fn the_daemons_file_is_read_and_changed_one_key_at_a_time() {
        // Issue 941: show and check read; a value sets the key, in TOML
        // whatever its JSON type, and none takes the key out.

        let words = |text: &str| -> Result<Vec<String>, String> {
            Ok(text.split(' ').map(str::to_owned).collect())
        };

        assert_eq!(
            command("daemon_config", json!({"action": "show", "full": true})),
            words("daemon config show --full")
        );
        assert_eq!(
            command("daemon_config", json!({"action": "check"})),
            words("daemon config check")
        );
        assert_eq!(
            command(
                "set_daemon_config",
                json!({"key": "daemon.detours", "value": true, "restart": true})
            ),
            words("daemon config set daemon.detours true --restart")
        );
        assert_eq!(
            command(
                "set_daemon_config",
                json!({"key": "limits.max_body_size", "value": "50MB"})
            ),
            words("daemon config set limits.max_body_size 50MB")
        );
        assert_eq!(
            command(
                "set_daemon_config",
                json!({"key": "proxy.trusted", "value": ["10.0.0.0/8"]})
            ),
            words("daemon config set proxy.trusted [\"10.0.0.0/8\"]")
        );
        assert_eq!(
            command("set_daemon_config", json!({"key": "limits.max_body_size"})),
            words("daemon config unset limits.max_body_size")
        );

        let specs = specs();
        let changes = |name: &str| specs.iter().find(|spec| spec.name == name).unwrap().changes;
        assert!(!changes("daemon_config") && changes("set_daemon_config"));
    }

    #[test]
    fn tools_become_the_muructl_commands_they_name() {
        assert_eq!(
            command("list", json!({"what": "releases", "app": "shop"})),
            Ok(vec!["release".into(), "list".into(), "shop".into()])
        );
        assert_eq!(
            command("detours", json!({"action": "list"})),
            Ok(vec!["detour".into(), "list".into()])
        );
        assert_eq!(
            command(
                "preview",
                json!({"target": "shop@r2", "host": "shop.localhost", "valid_for": "10m"})
            ),
            Ok(vec![
                "preview".into(),
                "--print".into(),
                "shop@r2".into(),
                "--host".into(),
                "shop.localhost".into(),
                "--valid-for".into(),
                "10m".into()
            ])
        );
        assert_eq!(
            command("preview", json!({})),
            Ok(vec!["preview".into(), "--print".into()])
        );
        assert_eq!(
            command("detour_traffic", json!({"traffic": "all"})),
            Ok(vec!["detour".into(), "traffic".into(), "all".into()])
        );
        assert_eq!(
            command(
                "detour_traffic",
                json!({"detour": "shop", "traffic": "share=10", "for": "10m"})
            ),
            Ok(vec![
                "detour".into(),
                "traffic".into(),
                "shop".into(),
                "share=10".into(),
                "--for".into(),
                "10m".into()
            ])
        );
        assert_eq!(
            command(
                "deploy",
                json!({"app": "shop", "source": "/srv/shop", "wait": false})
            ),
            Ok(vec![
                "deploy".into(),
                "shop".into(),
                "/srv/shop".into(),
                "--no-wait".into()
            ])
        );
        assert_eq!(
            command(
                "rollout",
                json!({"action": "canary", "release": "shop@r4", "steps": [10, 50]})
            ),
            Ok(vec![
                "rollout".into(),
                "canary".into(),
                "shop@r4".into(),
                "--steps".into(),
                "10,50".into()
            ])
        );
        assert_eq!(
            command("logs", json!({"target": "shop", "lines": 5000})),
            Ok(vec![
                "logs".into(),
                "shop".into(),
                "--lines".into(),
                "1000".into()
            ])
        );
        assert!(command("debug", json!({"what": "exec", "target": "shop"})).is_err());
        assert!(command("debug", json!({"what": "stacks"})).is_err());
        assert_eq!(
            command("debug", json!({"what": "request", "request_id": "A1"})),
            Ok(vec!["debug".into(), "request".into(), "A1".into()])
        );
        assert_eq!(
            command("truncate_logs", json!({"access": true, "keep": "1MB"})),
            Ok(vec![
                "logs".into(),
                "truncate".into(),
                "--access".into(),
                "--keep".into(),
                "1MB".into()
            ]),
            "without yes the command runs with no --yes, and refuses"
        );
        assert_eq!(
            command("prune_logs", json!({"keep": 2, "dry_run": true})),
            Ok(vec![
                "logs".into(),
                "prune".into(),
                "--keep".into(),
                "2".into(),
                "--dry-run".into()
            ])
        );

        assert_eq!(
            command("prune_releases", json!({"app": "shop", "keep": 2})),
            Ok(vec![
                "release".into(),
                "prune".into(),
                "shop".into(),
                "--keep".into(),
                "2".into()
            ]),
            "without yes the command runs with no --yes, and refuses"
        );
        assert_eq!(
            command("clear_cache", json!({"area": "user", "dry_run": true})),
            Ok(vec![
                "cache".into(),
                "clear".into(),
                "user".into(),
                "--dry-run".into()
            ])
        );
        assert_eq!(
            command("remove_release", json!({"release": "shop@r1", "yes": true})),
            Ok(vec![
                "release".into(),
                "remove".into(),
                "shop@r1".into(),
                "--yes".into()
            ])
        );

        // Every environment value is for a person at a terminal, never
        // for the agent's context.

        assert_eq!(
            command(
                "debug",
                json!({"what": "inspect", "target": "shop", "env": true})
            ),
            Ok(vec!["debug".into(), "inspect".into(), "shop".into()])
        );
        assert_eq!(
            command(
                "run_command",
                json!({"target": "shop@r2", "name": "add-user", "inputs": {"username": "bob"},
                       "secret_inputs": {"password": "local/admin"}})
            ),
            Ok(vec![
                "command".into(),
                "run".into(),
                "shop@r2".into(),
                "add-user".into(),
                "--input".into(),
                "username=bob".into(),
                "--secret-input".into(),
                "password=local/admin".into()
            ])
        );
        assert!(
            command(
                "run_command",
                json!({"target": "shop", "name": "x", "inputs": "a=b"})
            )
            .is_err()
        );
        assert_eq!(
            command("release", json!({})),
            Err("release is required".to_owned())
        );
    }

    #[test]
    fn tool_names_are_unique_and_schemas_name_their_required_arguments() {
        let specs = specs();

        for spec in &specs {
            assert_eq!(
                specs.iter().filter(|other| other.name == spec.name).count(),
                1
            );

            for required in spec.required {
                assert!(
                    spec.properties.get(*required).is_some(),
                    "{} requires {required}",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn a_command_result_keeps_the_output_and_the_ending() {
        let printed = [
            r#"{"release":"r1","line":"migrating","stderr":false,"finished":false}"#,
            r#"{"release":"r1","line":"warning","stderr":true,"finished":false}"#,
            r#"{"release":"r1","line":"","stderr":false,"finished":true,"exit_code":2,"message":"exited with status 2 after 3s","ok":false}"#,
        ]
        .join("\n");
        let result = super::command_result(&printed, "");
        assert_eq!(result.is_error, Some(true));

        let text = &result.content[0].as_text().expect("text").text;
        let answer: serde_json::Value = serde_json::from_str(text).expect("JSON");
        assert_eq!(answer["output"], json!(["migrating", "stderr: warning"]));
        assert_eq!(answer["exit_code"], 2);
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["release"], "r1");

        // Success is what the command's end says, not its status alone.

        let ran = r#"{"release":"r1","line":"","stderr":false,"finished":true,"exit_code":0,"message":"exited with status 0 after 1s","ok":true}"#;
        assert_eq!(super::command_result(ran, "").is_error, Some(false));
        let stopped = r#"{"release":"r1","line":"","stderr":false,"finished":true,"exit_code":0,"message":"stopped because it ran past its timeout of 1s; it exited with status 0 after 1s","ok":false}"#;
        assert_eq!(super::command_result(stopped, "").is_error, Some(true));

        let refused = super::command_result("{\n  \"error\": \"shop needs the input who\"\n}", "");
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(
            refused.content[0].as_text().expect("text").text,
            "shop needs the input who"
        );
    }

    #[test]
    fn the_guide_is_embedded() {
        assert!(
            PAGES
                .iter()
                .any(|(name, text)| *name == "reference/json-output" && text.contains("--json"))
        );
    }

    #[test]
    fn the_tools_reference_matches_the_tools() {
        let page = include_str!("../../../docs/reference/mcp-tools.md");
        let mut listed: Vec<(String, bool)> = page
            .lines()
            .filter_map(|line| line.strip_prefix("| `"))
            .filter_map(|rest| {
                let (name, rest) = rest.split_once("` | ")?;
                let kind = rest.split(" |").next()?;
                Some((name.to_owned(), kind == "changes"))
            })
            .collect();
        let mut tools: Vec<(String, bool)> = specs()
            .iter()
            .map(|spec| (spec.name.to_owned(), spec.changes))
            .collect();
        listed.sort();
        tools.sort();

        assert_eq!(
            listed, tools,
            "docs/reference/mcp-tools.md and the tools disagree"
        );
    }
}
