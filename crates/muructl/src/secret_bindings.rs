//! The secrets of a project under `muructl run` and `muructl serve`
//! (ADR 0123, issue 1185). A project names a secret, and here there is
//! no store: each name is bound to a variable or a file by the layer
//! for the one application (muru.local.toml, muru.serve.toml), by the
//! operator's (the serve file, a `MURU_SERVE_SECRET_NAME` variable, a
//! `--secret` option), and with no binding the value is the variable of
//! the secret's own variable name in the environment muructl has. A
//! value is never part of what this module says.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muru_config::SecretBinding;
use muru_controller::model::EnvSpec;

/// The variables of the environment that bind secrets under serve:
/// `MURU_SERVE_SECRET_` and the secret's name in upper case.
pub const ENV_PREFIX: &str = "MURU_SERVE_SECRET_";

/// One binding: what it names, the directory a relative file is taken
/// from, and what gave it, as a start says it.
#[derive(Debug, Clone)]
struct Bound {
    binding: SecretBinding,
    directory: PathBuf,
    from: String,
}

/// The bindings of one run, and the environment an unbound secret is
/// looked for in.
#[derive(Debug, Clone, Default)]
pub struct Bindings {
    bound: BTreeMap<String, Bound>,
    environment: BTreeMap<String, String>,
    /// Where an unbound secret is to be bound, for the refusal.
    table: String,
}

/// One secret a project names, for one variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub secret: String,
    pub variable: String,
    pub as_file: bool,
}

impl Bindings {
    /// No bindings, over the environment muructl has. `table` is where a
    /// refusal says to bind a secret: `muru.local.toml [secrets]`.
    pub fn new(table: &str) -> Self {
        Self {
            bound: BTreeMap::new(),
            environment: std::env::vars().collect(),
            table: table.to_owned(),
        }
    }

    /// Add a layer below those already added: a name a layer above binds
    /// stays as that layer has it.
    pub fn layer(
        &mut self,
        bindings: &BTreeMap<String, SecretBinding>,
        directory: &Path,
        from: &str,
    ) {
        for (name, binding) in bindings {
            self.bound.entry(name.clone()).or_insert_with(|| Bound {
                binding: binding.clone(),
                directory: directory.to_path_buf(),
                from: from.to_owned(),
            });
        }
    }

    /// Add the `--secret NAME=env:VARIABLE` or `NAME=file:PATH` options
    /// as a layer, a relative file taken from the current directory.
    pub fn options(&mut self, options: &[String]) -> Result<(), String> {
        let mut layer = BTreeMap::new();

        for option in options {
            let (name, binding) = option.split_once('=').ok_or_else(|| {
                format!("--secret {option}: expected NAME=env:VARIABLE or NAME=file:PATH")
            })?;
            muru_config::check_secret_name(name).map_err(|error| format!("--secret {error}"))?;
            let binding = SecretBinding::parse(binding)
                .map_err(|error| format!("--secret {name}: {error}"))?;
            layer.insert(name.to_owned(), binding);
        }

        let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        self.layer(&layer, &directory, "--secret");
        Ok(())
    }

    /// Add the `MURU_SERVE_SECRET_NAME` variables as a layer.
    pub fn variables(&mut self) -> Result<(), String> {
        let mut layer = BTreeMap::new();

        for (variable, value) in &self.environment {
            let Some(name) = variable.strip_prefix(ENV_PREFIX) else {
                continue;
            };

            let name = name.to_ascii_lowercase();
            muru_config::check_secret_name(&name)
                .map_err(|error| format!("{variable}: {error}"))?;
            let binding =
                SecretBinding::parse(value).map_err(|error| format!("{variable}: {error}"))?;
            layer.insert(name, binding);
        }

        let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        for (name, binding) in layer {
            let from = format!("{ENV_PREFIX}{}", name.to_ascii_uppercase());
            self.layer(&BTreeMap::from([(name, binding)]), &directory, &from);
        }

        Ok(())
    }

    /// Lay the variables of the run's `.env` file over the environment an
    /// unbound secret, or one bound to a variable, is read from.
    pub fn with_environment(&mut self, variables: &[(String, String)]) {
        for (name, value) in variables {
            self.environment.insert(name.clone(), value.clone());
        }
    }

    /// Where the secret of `named` comes from, as a start says it, or
    /// why it cannot be delivered. Nothing is read.
    pub fn source(&self, named: &Named) -> Result<String, String> {
        let subject = format!("secret {} ({})", named.secret, named.variable);

        let Some(bound) = self.bound.get(&named.secret) else {
            let variable = fallback(named);

            return if self.environment.contains_key(&variable) {
                Ok(if named.as_file {
                    format!("{variable} from the environment")
                } else {
                    "from the environment".to_owned()
                })
            } else {
                Err(format!(
                    "{subject} is not bound: set {variable}, or bind it in {}",
                    self.table
                ))
            };
        };

        match (&bound.binding.env, &bound.binding.file) {
            (Some(variable), _) if named.as_file => Err(format!(
                "{subject} is delivered as a file, and {} binds it to the variable {variable}: \
                 bind it to a file",
                bound.from
            )),
            (Some(variable), _) if !self.environment.contains_key(variable) => Err(format!(
                "{subject}: the variable {variable}, which {} binds it to, is not set",
                bound.from
            )),
            (Some(variable), _) => Ok(format!("the variable {variable} ({})", bound.from)),
            (None, Some(file)) => {
                let path = bound.directory.join(file);

                if path.is_file() {
                    Ok(format!("the file {} ({})", path.display(), bound.from))
                } else {
                    Err(format!(
                        "{subject}: the file {}, which {} binds it to, is not there",
                        path.display(),
                        bound.from
                    ))
                }
            }
            (None, None) => Err(format!("{subject}: {} binds it to nothing", bound.from)),
        }
    }

    /// The variable and value the entry's secret gives the process: the
    /// variable itself, or `NAME_FILE` with the path of the file for one
    /// delivered as a file.
    pub fn deliver(&self, entry: &EnvSpec) -> Result<Vec<(String, String)>, String> {
        let Some(secret) = &entry.secret_name else {
            return Err(format!(
                "env {}: a secret named by store and key is resolved by a daemon, which has \
                 the stores",
                entry.name
            ));
        };

        let named = Named {
            secret: secret.clone(),
            variable: entry.name.clone(),
            as_file: entry.as_file,
        };
        self.source(&named)?;
        let subject = format!("secret {} ({})", named.secret, named.variable);

        let Some(bound) = self.bound.get(secret) else {
            let variable = fallback(&named);
            let value = self.environment.get(&variable).cloned().unwrap_or_default();
            return Ok(vec![(variable, value)]);
        };

        if let Some(variable) = &bound.binding.env {
            let value = self.environment.get(variable).cloned().unwrap_or_default();
            return Ok(vec![(entry.name.clone(), value)]);
        }

        let path = bound
            .directory
            .join(bound.binding.file.as_deref().unwrap_or_default());

        if entry.as_file {
            return Ok(vec![(
                format!("{}_FILE", entry.name),
                path.display().to_string(),
            )]);
        }

        let text = std::fs::read_to_string(&path).map_err(|error| {
            format!(
                "{subject}: reading the file {}, which {} binds it to, failed: {error}",
                path.display(),
                bound.from
            )
        })?;

        Ok(vec![(
            entry.name.clone(),
            text.trim_end_matches(['\n', '\r']).to_owned(),
        )])
    }

    /// A binding that names a secret the project does not, as a warning
    /// for each.
    pub fn unused(&self, table: &muru_config::ToolMuru) -> Vec<String> {
        let known = muru_config::project_secrets(table);

        self.bound
            .iter()
            .filter(|(name, _)| !known.contains_key(*name))
            .map(|(name, bound)| {
                format!(
                    "warning: {} binds the secret {name}, which the project does not name",
                    bound.from
                )
            })
            .collect()
    }
}

/// The variable an unbound secret is read from: its own, or `NAME_FILE`
/// for one delivered as a file.
fn fallback(named: &Named) -> String {
    if named.as_file {
        format!("{}_FILE", named.variable)
    } else {
        named.variable.clone()
    }
}

/// Each secret the project names, with each variable that takes it: the
/// application's, then its commands' and its services'.
pub fn named(table: &muru_config::ToolMuru) -> Vec<Named> {
    let tables = std::iter::once(&table.env)
        .chain(table.commands.values().map(|command| &command.env))
        .chain(table.services.values().map(|service| &service.env));
    let mut all: Vec<Named> = Vec::new();

    for env in tables {
        for (variable, value) in env {
            if let muru_config::EnvValue::Secret(muru_config::SecretValue {
                secret: muru_config::SecretSource::Named(secret),
                deliver,
            }) = value
            {
                let named = Named {
                    secret: secret.clone(),
                    variable: variable.clone(),
                    as_file: deliver.as_deref() == Some("file"),
                };

                if !all.contains(&named) {
                    all.push(named);
                }
            }
        }
    }

    all
}

#[cfg(test)]
mod tests {
    use super::{Bindings, Named};
    use muru_config::SecretBinding;
    use std::collections::BTreeMap;

    fn named(secret: &str, variable: &str, as_file: bool) -> Named {
        Named {
            secret: secret.to_owned(),
            variable: variable.to_owned(),
            as_file,
        }
    }

    fn bindings(environment: &[(&str, &str)]) -> Bindings {
        Bindings {
            bound: BTreeMap::new(),
            environment: environment
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            table: "muru.local.toml [secrets]".to_owned(),
        }
    }

    #[test]
    fn an_unbound_secret_is_the_variable_of_its_name_or_is_refused() {
        let found = bindings(&[("DB_PASSWORD", "hunter2"), ("API_KEY_FILE", "/run/key")]);
        assert_eq!(
            found.source(&named("db_password", "DB_PASSWORD", false)),
            Ok("from the environment".to_owned())
        );
        assert_eq!(
            found.source(&named("api_key", "API_KEY", true)),
            Ok("API_KEY_FILE from the environment".to_owned())
        );

        let none = bindings(&[]);
        assert_eq!(
            none.source(&named("db_password", "DB_PASSWORD", false)),
            Err(
                "secret db_password (DB_PASSWORD) is not bound: set DB_PASSWORD, or bind it in \
                 muru.local.toml [secrets]"
                    .to_owned()
            )
        );
        assert_eq!(
            none.source(&named("api_key", "API_KEY", true)),
            Err(
                "secret api_key (API_KEY) is not bound: set API_KEY_FILE, or bind it in \
                 muru.local.toml [secrets]"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_layer_above_keeps_its_binding_and_a_value_is_never_in_what_is_said() {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::write(directory.path().join("key"), "s3cret\n").expect("write");
        let mut found = bindings(&[("SHOP_DB", "hunter2")]);
        found
            .options(&["db_password=env:SHOP_DB".to_owned()])
            .expect("options");
        found.layer(
            &BTreeMap::from([
                (
                    "db_password".to_owned(),
                    SecretBinding {
                        env: Some("OTHER".to_owned()),
                        file: None,
                    },
                ),
                (
                    "api_key".to_owned(),
                    SecretBinding {
                        env: None,
                        file: Some("key".to_owned()),
                    },
                ),
            ]),
            directory.path(),
            "muru.local.toml",
        );

        let source = found
            .source(&named("db_password", "DB_PASSWORD", false))
            .expect("source");
        assert_eq!(source, "the variable SHOP_DB (--secret)");
        assert!(!source.contains("hunter2"));

        let entry = |name: &str, secret: &str, as_file: bool| muru_controller::model::EnvSpec {
            secret_name: Some(secret.to_owned()),
            as_file,
            ..muru_controller::model::EnvSpec::plain(name, "")
        };
        assert_eq!(
            found.deliver(&entry("DB_PASSWORD", "db_password", false)),
            Ok(vec![("DB_PASSWORD".to_owned(), "hunter2".to_owned())])
        );
        assert_eq!(
            found.deliver(&entry("API_KEY", "api_key", false)),
            Ok(vec![("API_KEY".to_owned(), "s3cret".to_owned())])
        );
        assert_eq!(
            found.deliver(&entry("API_KEY", "api_key", true)),
            Ok(vec![(
                "API_KEY_FILE".to_owned(),
                directory.path().join("key").display().to_string()
            )])
        );

        let refused = found
            .source(&named("db_password", "DB_PASSWORD", true))
            .expect_err("refused");
        assert!(refused.contains("bind it to a file"), "{refused}");
    }
}
