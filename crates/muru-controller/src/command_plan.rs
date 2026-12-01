//! What a deploy's dry run shows of a release's command lines (issue
//! 1053, section 8.7.2): each line as written, and as far as a dry run
//! can resolve it, through the code a start resolves it with
//! (`templates::arguments` and `templates::resolve_over`). Places, vars
//! and `${env:NAME}` are resolved against what the release's processes
//! would start with now; a reference that only a start or a run gives a
//! value is left as written, with a note saying when it gets one; a line
//! that would be refused when it is prepared says why.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use muru_config::templates::{self, Kind, References, Scope};
use muru_proto::admin::v1 as pb;

use crate::model::{EnvSpec, ReleaseSpec};

/// What a planned release's command lines are resolved from: what its
/// processes would start with, its secrets left out, and what gives its
/// places and vars.
pub struct Context<'a> {
    /// The environment the release's processes would start with, what
    /// Muru sets included and its secrets left out.
    pub env: &'a [(String, String)],
    /// The release's places and vars.
    pub places: &'a crate::places::Places,
    /// The release's source, which a relative place is taken from.
    pub source: &'a Path,
    /// The layer each of the release's command tables came from, by
    /// `command`, `services` and `commands`.
    pub layers: &'a BTreeMap<String, String>,
}

/// The kind of a managed server's command line in a plan.
pub const SERVER: &str = "server";
/// The kind of a service's command line in a plan.
pub const SERVICE: &str = "service";
/// The kind of a declared command's line in a plan.
pub const COMMAND: &str = "command";

/// One resolved line of a plan: the service's instance it is for, when
/// it is for one, and its arguments or why it would be refused.
type Resolved = (Option<u32>, Result<Vec<String>, String>);

/// Every command line the release would run, as a plan lists it: its
/// managed server's `command`, each service's `command` and each
/// declared command's `run`.
pub fn planned(spec: &ReleaseSpec, context: &Context<'_>) -> Vec<pb::PlannedCommand> {
    let secrets = EnvSpec::secrets(&spec.env);
    let declared = EnvSpec::declared_env(&spec.env);
    let mut planned = Vec::new();

    if let Some(http) = &spec.http {
        let mut line = written(SERVER, "", context.layers.get("command"), &http.command);

        // Each instance's address is the start's to give.

        let address = match http.bind {
            muru_config::ServerBind::Unix => "socket",
            _ => "address",
        };

        let later = Later::new(|kind, name| match (kind, name) {
            (Kind::Server, "bind") => Some(format!("each instance's {address}, given at start")),
            (Kind::Server, "socket") => Some("each instance's socket, given at start".to_owned()),
            (Kind::Server, "port") => Some("each instance's port, given at start".to_owned()),
            (Kind::Server, "index") => Some("each instance's index, given at start".to_owned()),
            _ => None,
        });

        let resolved = templates::arguments(
            "command",
            &http.command,
            context.env,
            &declared,
            References {
                scope: Scope::SERVER,
                names: &context.places.of(context.source),
                own: &|kind, name| later.value(kind, name),
                secret: &|name| secrets.contains(name),
            },
        );

        finish(&mut line, vec![(None, resolved)], later);
        planned.push(line);
    }

    for (name, table) in &spec.services {
        planned.push(service(name, table, &secrets, context));
    }

    for command in spec
        .commands
        .iter()
        .filter(|command| !command.run.is_empty())
    {
        planned.push(declared_command(command, &secrets, context));
    }

    planned
}

/// A service's line, resolved for each instance over the release's
/// environment with its own variables, whose templates are resolved for
/// each instance too. The instances' lines are given apart only where
/// they differ.
fn service(
    name: &str,
    table: &muru_config::Service,
    secrets: &BTreeSet<String>,
    context: &Context<'_>,
) -> pb::PlannedCommand {
    let mut line = written(
        SERVICE,
        name,
        context.layers.get("services"),
        &table.command,
    );
    let instances = crate::services::instances_of(table);
    line.instances = instances;

    let later = Later::new(|kind, name| match (kind, name) {
        (Kind::Service, "run_dir") => {
            Some("each instance's own directory, given at start".to_owned())
        }
        _ => None,
    });

    let specs = table
        .env
        .iter()
        .map(|(variable, value)| {
            crate::config::env_spec_from_table(Scope::SERVICE, variable, value)
        })
        .collect::<Result<Vec<_>, _>>();

    let specs = match specs {
        Ok(specs) => specs,
        Err(error) => {
            line.error = error;
            return line;
        }
    };

    let declared = EnvSpec::declared_env(&specs);
    let names = context.places.of(context.source);

    // One resolution for each instance, the index being the one value of
    // its own a dry run knows.

    let resolved: Vec<Resolved> = (0..instances)
        .map(|index| {
            let own = |kind: Kind, name: &str| match (kind, name) {
                (Kind::Service, "index") => Ok(index.to_string()),
                (kind, name) => later.value(kind, name),
            };
            let references = References {
                scope: Scope::SERVICE,
                names: &names,
                own: &own,
                secret: &|name| secrets.contains(name),
            };

            let resolved = own_values(&specs, context)
                .and_then(|values| {
                    templates::resolve_over(values, &declared, context.env, references)
                })
                .and_then(|own_env| {
                    let mut env = context.env.to_vec();
                    env.extend(own_env);
                    templates::arguments("command", &table.command, &env, &declared, references)
                });

            (Some(index), resolved)
        })
        .collect();

    // The same line for every instance is given once.

    let same = resolved.windows(2).all(|pair| pair[0].1 == pair[1].1);

    let resolved = if same {
        resolved
            .into_iter()
            .take(1)
            .map(|(_, line)| (None, line))
            .collect()
    } else {
        resolved
    };

    finish(&mut line, resolved, later);
    line
}

/// A declared command's `run`, over the release's environment with its
/// own variables. Its inputs are given when it runs, so each is left as
/// written, in its line and in a variable that takes one.
fn declared_command(
    command: &crate::model::CommandSpec,
    secrets: &BTreeSet<String>,
    context: &Context<'_>,
) -> pb::PlannedCommand {
    let mut line = written(
        COMMAND,
        &command.name,
        context.layers.get("commands"),
        &command.run,
    );

    let later = Later::new(|kind, _| match kind {
        Kind::Input => Some("given when the command runs".to_owned()),
        _ => None,
    });

    let declared = crate::commands::declared_env(&command.env, &command.inputs);
    let names = context.places.of(context.source);
    let references = References {
        scope: Scope::COMMAND,
        names: &names,
        own: &|kind, name| later.value(kind, name),
        secret: &|name| secrets.contains(name),
    };

    // A variable given an input whole stands for it as written.

    let resolved = own_values(&command.env, context)
        .map(|mut values| {
            values.extend(command.env.iter().filter_map(|entry| {
                entry
                    .input
                    .as_ref()
                    .map(|input| (entry.name.clone(), format!("${{input:{input}}}")))
            }));
            values
        })
        .and_then(|values| templates::resolve_over(values, &declared, context.env, references))
        .and_then(|own_env| {
            let mut env = context.env.to_vec();
            env.extend(own_env);
            templates::arguments("run", &command.run, &env, &declared, references)
        });

    finish(&mut line, vec![(None, resolved)], later);
    line
}

/// The values of a table's variables that are text or a place; a secret
/// has none in a dry run, and a line that refers to one is refused for
/// that by what its table declares.
fn own_values(specs: &[EnvSpec], context: &Context<'_>) -> Result<Vec<(String, String)>, String> {
    let mut values = Vec::new();

    for entry in specs.iter().filter(|entry| entry.input.is_none()) {
        if let crate::commands::Given::Value(value) =
            crate::commands::given(entry, context.source, context.places)?
        {
            values.push((entry.name.clone(), value));
        }
    }

    Ok(values)
}

/// A line as written, before it is resolved.
fn written(kind: &str, name: &str, layer: Option<&String>, line: &[String]) -> pb::PlannedCommand {
    pb::PlannedCommand {
        kind: kind.to_owned(),
        name: name.to_owned(),
        layer: layer.cloned().unwrap_or_default(),
        written: line.to_vec(),
        ..pb::PlannedCommand::default()
    }
}

/// Put what was resolved into the line: its resolved lines, or why it
/// would be refused, and a note for each reference left as written.
fn finish(
    line: &mut pb::PlannedCommand,
    resolved: Vec<Resolved>,
    later: Later<impl Fn(Kind, &str) -> Option<String>>,
) {
    for (instance, arguments) in resolved {
        match arguments {
            Ok(arguments) => line.lines.push(pb::PlannedLine {
                instance,
                arguments,
            }),
            Err(error) => {
                line.lines.clear();
                line.error = error;
                break;
            }
        }
    }

    line.later = later.notes.into_inner().into_iter().collect();
}

/// The references of a line that only a start or a run gives a value:
/// each is left as written, and noted with when it gets its value.
struct Later<F: Fn(Kind, &str) -> Option<String>> {
    when: F,
    notes: RefCell<BTreeSet<String>>,
}

impl<F: Fn(Kind, &str) -> Option<String>> Later<F> {
    fn new(when: F) -> Self {
        Self {
            when,
            notes: RefCell::new(BTreeSet::new()),
        }
    }

    /// The reference as written, when it is one a start or a run gives,
    /// else why it has no value, as a start would say it.
    fn value(&self, kind: Kind, name: &str) -> Result<String, String> {
        let reference = format!("${{{}:{name}}}", kind.prefix());

        match (self.when)(kind, name) {
            Some(when) => {
                self.notes
                    .borrow_mut()
                    .insert(format!("{reference} is {when}"));
                Ok(reference)
            }
            None => Err(format!("has {reference}, which is not known here")),
        }
    }
}

/// The text of a resolved line, its arguments separated by spaces and
/// each that needs it quoted, as a plan prints it.
pub fn shown(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| {
            if !argument.is_empty()
                && argument
                    .chars()
                    .all(|c| !c.is_whitespace() && !matches!(c, '\'' | '"' | '\\'))
            {
                argument.clone()
            } else {
                format!("'{}'", argument.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a plan says of one line, as `muructl deploy --dry-run` prints it:
/// its heading with the layer, the line as written, then each resolved
/// line, the notes and why it would fail.
pub fn lines(planned: &pb::PlannedCommand) -> Vec<String> {
    let layer = match planned.layer.as_str() {
        "" => String::new(),
        layer => format!(" ({layer})"),
    };

    let written = shown(&planned.written);

    let (mut lines, key, resolved_key) = match planned.kind.as_str() {
        SERVER => (
            vec![format!("server command {written}{layer}")],
            None,
            "now",
        ),
        SERVICE => (
            vec![format!(
                "service {}, {}{layer}",
                planned.name,
                crate::services::counted(planned.instances)
            )],
            Some("command"),
            "now",
        ),
        _ => (
            vec![format!("command {}{layer}", planned.name)],
            Some("run"),
            "now",
        ),
    };

    if let Some(key) = key {
        lines.push(format!("    {key} {written}"));
    }

    for line in &planned.lines {
        match line.instance {
            Some(index) => lines.push(format!("    instance {index}: {}", shown(&line.arguments))),
            None => lines.push(format!("    {resolved_key} {}", shown(&line.arguments))),
        }
    }

    for note in &planned.later {
        lines.push(format!("        ({note})"));
    }

    if !planned.error.is_empty() {
        lines.push(format!("    would fail at start: {}", planned.error));
    }

    lines
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_plan_resolves_what_a_dry_run_knows_and_leaves_the_rest_as_written() {
        let mut spec = crate::store::tests::spec();
        spec.services = toml::from_str(
            "[worker]\n\
             command = ['celery', '-Q', '${var:queue}', '-n', 'worker${service:index}@%h', \
             '--logfile', '${place:data}/logs/worker.log']\n\
             instances = 2\n\
             [beat]\n\
             command = ['celery', 'beat', '--pidfile', '${service:run_dir}/beat.pid', \
             '--loglevel', '${env:LEVEL}']\n\
             [broken]\n\
             command = ['sleep', '${env:NOT_SET}']\n\
             [leaky]\n\
             command = ['curl', '--token', '${env:TOKEN}']\n",
        )
        .unwrap();
        spec.commands = crate::config::resolve_commands(
            &toml::from_str(
                "[export]\n\
                 run = ['python', 'export.py', '--day', '${input:day}', \
                 '--out', '${place:data}/exports/${input:day}.csv']\n\
                 inputs.day = { required = true }\n\
                 env.NAME = { input = 'day' }\n",
            )
            .unwrap(),
        )
        .unwrap();
        spec.env = vec![
            EnvSpec::plain("LEVEL", "info"),
            EnvSpec {
                value: None,
                secret_store: Some("vault".to_owned()),
                secret_key: Some("token".to_owned()),
                ..EnvSpec::plain("TOKEN", "")
            },
        ];

        let places = crate::places::Places {
            data: Some(muru_config::places::DataDirs::new(
                PathBuf::from("/srv/data/shop"),
                None,
                None,
            )),
            vars: BTreeMap::from([("queue".to_owned(), "shop-production".to_owned())]),
            ..crate::places::Places::default()
        };
        let layers = BTreeMap::from([
            ("services".to_owned(), "[tool.muru.services]".to_owned()),
            ("commands".to_owned(), "[tool.muru.commands]".to_owned()),
        ]);
        let env = [("LEVEL".to_owned(), "info".to_owned())];
        let planned = planned(
            &spec,
            &Context {
                env: &env,
                places: &places,
                source: Path::new("/srv/shop"),
                layers: &layers,
            },
        );
        let shown: Vec<Vec<String>> = planned.iter().map(lines).collect();

        // A service whose instances differ has a line for each.

        assert_eq!(
            shown[3],
            [
                "service worker, 2 instances ([tool.muru.services])",
                "    command celery -Q ${var:queue} -n worker${service:index}@%h --logfile \
                 ${place:data}/logs/worker.log",
                "    instance 0: celery -Q shop-production -n worker0@%h --logfile \
                 /srv/data/shop/logs/worker.log",
                "    instance 1: celery -Q shop-production -n worker1@%h --logfile \
                 /srv/data/shop/logs/worker.log",
            ]
        );

        // What only a start gives is left as written, with a note.

        assert_eq!(
            shown[0],
            [
                "service beat, 1 instance ([tool.muru.services])",
                "    command celery beat --pidfile ${service:run_dir}/beat.pid --loglevel \
                 ${env:LEVEL}",
                "    now celery beat --pidfile ${service:run_dir}/beat.pid --loglevel info",
                "        (${service:run_dir} is each instance's own directory, given at start)",
            ]
        );

        // A line that would be refused says why, a secret's included.

        assert_eq!(
            shown[1][2],
            "    would fail at start: command: the argument \"${env:NOT_SET}\" refers to \
             ${env:NOT_SET}, which is not set"
        );
        assert!(
            shown[2][2].contains("whose value is a secret"),
            "{:?}",
            shown[2]
        );

        // A declared command's inputs are given when it runs.

        assert_eq!(
            shown[4],
            [
                "command export ([tool.muru.commands])",
                "    run python export.py --day ${input:day} --out \
                 ${place:data}/exports/${input:day}.csv",
                "    now python export.py --day ${input:day} --out \
                 /srv/data/shop/exports/${input:day}.csv",
                "        (${input:day} is given when the command runs)",
            ]
        );
    }

    #[test]
    fn a_managed_servers_address_is_left_for_its_start() {
        let mut spec = crate::store::tests::spec();
        spec.http = Some(crate::model::HttpServerSpec {
            profile: muru_config::ServerProfile::Gunicorn,
            command: [
                "gunicorn",
                "--workers",
                "${env:WEB_CONCURRENCY}",
                "--bind",
                "${server:bind}",
                "legacy.wsgi:application",
            ]
            .map(str::to_owned)
            .to_vec(),
            bind: muru_config::ServerBind::Unix,
            instances: 1,
            readiness_path: None,
            readiness_timeout_ms: 0,
            stop_signal: None,
            restart: Default::default(),
            liveness: None,
        });
        let layers = BTreeMap::from([("command".to_owned(), "deploy flags".to_owned())]);
        let env = [("WEB_CONCURRENCY".to_owned(), "4".to_owned())];
        let places = crate::places::Places::default();
        let context = Context {
            env: &env,
            places: &places,
            source: Path::new("/srv/legacy"),
            layers: &layers,
        };

        assert_eq!(
            lines(&planned(&spec, &context)[0]),
            [
                "server command gunicorn --workers ${env:WEB_CONCURRENCY} --bind ${server:bind} \
                 legacy.wsgi:application (deploy flags)",
                "    now gunicorn --workers 4 --bind ${server:bind} legacy.wsgi:application",
                "        (${server:bind} is each instance's socket, given at start)",
            ]
        );

        // One that would be refused says why.

        let context = Context {
            env: &[],
            ..context
        };
        let planned = planned(&spec, &context);
        assert!(planned[0].lines.is_empty());
        assert!(
            planned[0].error.contains("${env:WEB_CONCURRENCY}"),
            "{}",
            planned[0].error
        );
    }

    #[test]
    fn an_argument_is_quoted_only_when_it_needs_it() {
        let line = ["sh", "-c", "echo it's done", ""].map(str::to_owned);
        assert_eq!(shown(&line), r#"sh -c 'echo it'\''s done' ''"#);
    }
}
