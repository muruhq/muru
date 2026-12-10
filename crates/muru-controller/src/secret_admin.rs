//! The Admin API's secret calls (design specification section 10.8,
//! issues 1228 and 1253): setting, removing and listing the values of a
//! file store. A call names a store and a
//! key, or an application and a secret by the name its project gives
//! it, for which the store and key are found as a deploy finds them.
//! Nothing here reads a value, and no message, answer or event holds
//! one. A key is checked by every call, a removal included: the daemon
//! writes and removes with its own rights, so an unchecked key would
//! reach files outside the store.

use std::collections::BTreeMap;
use std::path::Path;

use muru_proto::admin::v1 as pb;
use tonic::Status;

use crate::provision::Provisioning;
use crate::secrets::{Store, ValueError};

/// What a call names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A store and a key in it.
    Stored {
        /// The store, as `[secrets.store.NAME]` names it.
        store: String,
        /// The key.
        key: String,
    },
    /// A secret of an application, by the name its project gives it.
    Named {
        /// The application.
        app: String,
        /// The secret's name.
        secret: String,
    },
}

impl Target {
    /// The target of a request, which must name one.
    pub fn of(
        stored: Option<pb::SecretRef>,
        named: Option<pb::NamedSecret>,
    ) -> Result<Self, Status> {
        match (stored, named) {
            (Some(stored), None) => Ok(Self::Stored {
                store: stored.store,
                key: stored.key,
            }),
            (None, Some(named)) => Ok(Self::Named {
                app: named.app,
                secret: named.secret,
            }),
            _ => Err(Status::invalid_argument(
                "name a store and a key, or an application and a secret",
            )),
        }
    }
}

/// A key a call found, in a store of the daemon's.
#[derive(Debug, Clone)]
pub struct Found {
    /// The store.
    pub store: Store,
    /// The key in it.
    pub key: String,
    /// The application and secret the call named, when it named one.
    pub named: Option<(String, String)>,
}

impl Found {
    /// The key as messages and events name it, never with a value.
    pub fn label(&self) -> String {
        match &self.named {
            Some((app, secret)) => format!("{}/{} ({app}'s {secret})", self.store.name, self.key),
            None => format!("{}/{}", self.store.name, self.key),
        }
    }
}

/// One secret of an application and the key it reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Use {
    app: String,
    secret: String,
    variables: Vec<String>,
    bound: crate::model::BoundSecret,
}

impl Use {
    /// The use as a listing gives it.
    fn message(&self) -> pb::SecretUse {
        pb::SecretUse {
            app: self.app.clone(),
            secret: self.secret.clone(),
            variables: self.variables.clone(),
            from: self.bound.from.clone(),
        }
    }
}

/// The store a name names.
fn store_named(stores: &[Store], name: &str) -> Result<Store, Status> {
    stores
        .iter()
        .find(|store| store.name == name)
        .cloned()
        .ok_or_else(|| {
            Status::not_found(format!(
                "no secret store named {name}: the daemon's file declares {}",
                if stores.is_empty() {
                    "none".to_owned()
                } else {
                    stores
                        .iter()
                        .map(|store| store.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ))
        })
}

/// The application's settings; none set when there is no application
/// yet, so a secret can be given a value before the first deploy.
fn settings_of(state: &crate::store::Store, app: &str) -> crate::app_settings::AppSettings {
    state.app(app).map(|app| app.settings).unwrap_or_default()
}

/// The store and key a call names, the key checked.
pub fn find(
    state: &crate::store::Store,
    provisioning: &Provisioning,
    target: &Target,
) -> Result<Found, Status> {
    let stores = provisioning.secret_stores();

    let found = match target {
        Target::Stored { store, key } => Found {
            store: store_named(&stores, store)?,
            key: key.clone(),
            named: None,
        },
        Target::Named { app, secret } => {
            if !crate::model::valid_name(app) {
                return Err(Status::invalid_argument(format!(
                    "{app:?} is not a valid application name"
                )));
            }

            muru_config::check_secret_name(secret).map_err(Status::invalid_argument)?;

            let bound = crate::app_settings::binding_of(
                app,
                secret,
                &settings_of(state, app),
                provisioning.secret_default().as_ref(),
            )
            .map_err(Status::failed_precondition)?
            .ok_or_else(|| {
                Status::failed_precondition(format!(
                    "secret {secret} of {app} is not bound: bind it in [app.{app}.secrets] of \
                     an applied file or with muructl app set {app} --secret \
                     {secret}=STORE:KEY, or set [secrets.default] in the daemon's file"
                ))
            })?;

            Found {
                store: store_named(&stores, &bound.store)?,
                key: bound.key,
                named: Some((app.clone(), secret.clone())),
            }
        }
    };

    if found.store.directory().is_some() {
        crate::secrets::check_key(&found.key)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
    }

    Ok(found)
}

/// The directory of the store a call would write, which is a file
/// store: the values of an env or exec store are not Muru's to keep.
fn directory(found: &Found) -> Result<&Path, Status> {
    found.store.directory().ok_or_else(|| {
        Status::failed_precondition(format!(
            "secret store {} is not a file store: Muru does not keep its values, so it \
             neither sets nor removes them",
            found.store.name
        ))
    })
}

/// Why a write or a removal failed, as a status: what the caller gave
/// wrong, what is not there, a directory the daemon's user cannot
/// write, or what the daemon could not do.
fn refused(found: &Found, error: ValueError) -> Status {
    if let Some(unwritable) = error.unwritable(&found.store.name, "the daemon's user") {
        return Status::failed_precondition(format!("secret {}: {unwritable}", found.label()));
    }

    let message = format!("secret {}: {error}", found.label());

    match error {
        ValueError::NotFound(_) => Status::not_found(message),
        ValueError::Io { .. } | ValueError::Unwritable { .. } => Status::internal(message),
        ValueError::InvalidKey(_)
        | ValueError::EmptyValue
        | ValueError::TooLong(_)
        | ValueError::NotText => Status::invalid_argument(message),
    }
}

/// Set the value of the key a call names, replacing the old one in one
/// step. The answer is the key as a listing gives it.
pub fn set(
    state: &crate::store::Store,
    provisioning: &Provisioning,
    target: &Target,
    value: &str,
) -> Result<(Found, pb::Secret), Status> {
    let found = find(state, provisioning, target)?;
    let directory = directory(&found)?;

    crate::secrets::set_value(directory, &found.key, value)
        .map_err(|error| refused(&found, error))?;

    let answer = listed(state, provisioning, &found);
    Ok((found, answer))
}

/// Remove the value of the key a call names.
pub fn remove(
    state: &crate::store::Store,
    provisioning: &Provisioning,
    target: &Target,
) -> Result<(Found, pb::Secret), Status> {
    let found = find(state, provisioning, target)?;
    let directory = directory(&found)?;

    crate::secrets::remove_value(directory, &found.key).map_err(|error| refused(&found, error))?;

    let answer = listed(state, provisioning, &found);
    Ok((found, answer))
}

/// One key as a listing gives it, with what reaches it.
fn listed(state: &crate::store::Store, provisioning: &Provisioning, found: &Found) -> pb::Secret {
    let app = found.named.as_ref().map(|(app, _)| app.as_str());

    let uses = uses(state, provisioning, app)
        .into_iter()
        .filter(|used| used.bound.store == found.store.name && used.bound.key == found.key)
        .collect::<Vec<_>>();

    entry(&found.store, &found.key, &uses)
}

/// When a file store's key was last set, in Unix milliseconds.
fn set_at(store: &Store, key: &str) -> Option<u64> {
    let metadata = std::fs::metadata(store.directory()?.join(key)).ok()?;

    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|since| since.as_millis() as u64)
}

/// One key of a store with the secrets that reach it.
fn entry(store: &Store, key: &str, uses: &[Use]) -> pb::Secret {
    let has_value = store.has_value(key);

    pb::Secret {
        store: store.name.clone(),
        key: key.to_owned(),
        has_value,
        set_unix_ms: (has_value == Some(true))
            .then(|| set_at(store, key))
            .flatten(),
        uses: uses.iter().map(Use::message).collect(),
    }
}

/// Each secret of each application, or of `only`, with the key a
/// release made now would read it from. An application's secrets are
/// those its serving release names, or its newest when none serves,
/// those its settings bind, and those whose key under the daemon's
/// default has a value, so that one set before any release names it is
/// still the application's.
fn uses(state: &crate::store::Store, provisioning: &Provisioning, only: Option<&str>) -> Vec<Use> {
    let default = provisioning.secret_default();
    let stores = provisioning.secret_stores();

    // The keys of the default's store, read once for every application.

    let defaults_keys: Vec<String> = default
        .as_ref()
        .and_then(|default| stores.iter().find(|store| store.name == default.store))
        .and_then(Store::directory)
        .and_then(|directory| crate::secrets::list_values(directory).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(key, _)| key)
        .collect();

    let mut apps: Vec<String> = match only {
        Some(app) => vec![app.to_owned()],
        None => state
            .apps()
            .unwrap_or_default()
            .into_iter()
            .map(|app| app.name)
            .collect(),
    };

    apps.sort();
    let mut found = Vec::new();

    for app in apps {
        let record = state.app(&app).ok();
        let settings = record
            .as_ref()
            .map(|app| app.settings.clone())
            .unwrap_or_default();

        let release = record
            .as_ref()
            .and_then(|record| record.current.as_ref())
            .and_then(|id| state.release(&app, id).ok())
            .or_else(|| {
                state
                    .releases(Some(&app))
                    .ok()
                    .and_then(|releases| releases.into_iter().next())
            });

        let mut names: BTreeMap<String, Vec<String>> = release
            .map(|release| crate::app_settings::named_secrets(&release.spec))
            .unwrap_or_default();

        for secret in settings.secrets.keys() {
            names.entry(secret.clone()).or_default();
        }

        if let Some(default) = &default {
            for key in &defaults_keys {
                if let Some(secret) = default.secret_of(&app, key) {
                    names.entry(secret).or_default();
                }
            }
        }

        for (secret, variables) in names {
            let Ok(Some(bound)) =
                crate::app_settings::binding_of(&app, &secret, &settings, default.as_ref())
            else {
                continue;
            };

            found.push(Use {
                app: app.clone(),
                secret,
                variables,
                bound,
            });
        }
    }

    found
}

/// What a listing covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The keys of one file store.
    Store(String),
    /// The secrets of one application.
    App(String),
}

/// The keys of a file store that have a value, with each key a secret
/// reaches there that has none; or each secret of one application,
/// wherever it is kept. By store and key, and never with a value.
pub fn list(
    state: &crate::store::Store,
    provisioning: &Provisioning,
    scope: &Scope,
) -> Result<Vec<pb::Secret>, Status> {
    let stores = provisioning.secret_stores();

    let (uses, mut keys) = match scope {
        Scope::Store(name) => {
            let store = store_named(&stores, name)?;

            let Some(directory) = store.directory() else {
                return Err(Status::failed_precondition(format!(
                    "secret store {name} is not a file store: Muru does not keep its values, \
                     so it cannot list them"
                )));
            };

            let keys: Vec<(String, String)> = crate::secrets::list_values(directory)
                .map_err(|error| Status::internal(error.to_string()))?
                .into_iter()
                .map(|(key, _)| (name.clone(), key))
                .collect();

            let uses: Vec<Use> = uses(state, provisioning, None)
                .into_iter()
                .filter(|used| &used.bound.store == name)
                .collect();

            (uses, keys)
        }
        Scope::App(app) => {
            if !crate::model::valid_name(app) {
                return Err(Status::invalid_argument(format!(
                    "{app:?} is not a valid application name"
                )));
            }

            (uses(state, provisioning, Some(app)), Vec::new())
        }
    };

    keys.extend(
        uses.iter()
            .map(|used| (used.bound.store.clone(), used.bound.key.clone())),
    );
    keys.sort();
    keys.dedup();

    Ok(keys
        .into_iter()
        .map(|(store, key)| {
            let reaching: Vec<Use> = uses
                .iter()
                .filter(|used| used.bound.store == store && used.bound.key == key)
                .cloned()
                .collect();

            match stores.iter().find(|candidate| candidate.name == store) {
                Some(found) => entry(found, &key, &reaching),

                // A binding names a store the daemon's file does not
                // declare: the key has no value a release could read.
                None => pb::Secret {
                    store,
                    key,
                    has_value: Some(false),
                    set_unix_ms: None,
                    uses: reaching.iter().map(Use::message).collect(),
                },
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_reaches_only_a_checked_key_of_a_file_store() {
        let dir = std::env::temp_dir().join(format!("muru-secret-admin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("outside"), "kept").unwrap();

        let store = |name: &str, kind: crate::secrets::Kind| Store {
            name: name.to_owned(),
            kind,
        };
        let file = |name: &str| crate::secrets::Kind::File(dir.join(name));

        let state = crate::store::Store::in_memory().unwrap();
        let provisioning = Provisioning::for_daemon(&muru_config::Tools::default(), &dir);
        provisioning.set_secret_stores(vec![
            store("site", file("site")),
            store("mounted", file("mounted")),
            store("ci", crate::secrets::Kind::Env),
        ]);
        provisioning.set_secret_default(Some(muru_config::SecretDefault {
            store: "site".to_owned(),
            key: "${app:name}.${secret:name}".to_owned(),
        }));

        let stored = |store: &str, key: &str| Target::Stored {
            store: store.to_owned(),
            key: key.to_owned(),
        };
        let named = |app: &str, secret: &str| Target::Named {
            app: app.to_owned(),
            secret: secret.to_owned(),
        };

        // An application and a secret's name find the default's key,
        // with no application recorded yet, and the answer has no value.

        let (found, answer) =
            set(&state, &provisioning, &named("shop", "api_key"), "v1\n").unwrap();
        assert_eq!(found.label(), "site/shop.api_key (shop's api_key)");
        assert_eq!(
            std::fs::read_to_string(dir.join("site/shop.api_key")).unwrap(),
            "v1"
        );
        assert_eq!(answer.has_value, Some(true));
        assert_eq!(answer.uses[0].secret, "api_key");
        assert!(!format!("{answer:?}").contains("v1"));

        // The application's own binding is found before the default,
        // and its key is checked as any other: one that leads out of
        // the store is refused by a write and by a removal, and what
        // is outside stays.

        state
            .update_app_settings("shop", |settings| {
                settings.secrets.insert(
                    "api_key".to_owned(),
                    muru_config::SecretRef {
                        store: "site".to_owned(),
                        key: "../outside".to_owned(),
                    },
                );
                Ok(())
            })
            .unwrap()
            .unwrap();

        for target in [named("shop", "api_key"), stored("site", "../outside")] {
            let refused = set(&state, &provisioning, &target, "x").unwrap_err();
            assert_eq!(refused.code(), tonic::Code::InvalidArgument);
            assert!(refused.message().contains("is not a valid key"));
            let refused = remove(&state, &provisioning, &target).unwrap_err();
            assert_eq!(refused.code(), tonic::Code::InvalidArgument);
        }

        assert_eq!(
            std::fs::read_to_string(dir.join("outside")).unwrap(),
            "kept"
        );

        // What is not a file store is not written, and a target that
        // names nothing a secret could have is refused.

        for (target, code) in [
            (stored("ci", "TOKEN"), tonic::Code::FailedPrecondition),
            (stored("nowhere", "token"), tonic::Code::NotFound),
            (named("shop", "API_KEY"), tonic::Code::InvalidArgument),
            (named("Shop", "api_key"), tonic::Code::InvalidArgument),
        ] {
            assert_eq!(
                set(&state, &provisioning, &target, "x").unwrap_err().code(),
                code,
                "{target:?}"
            );
        }

        // Issue 1253: any file store is written, with no key to mark
        // it, and one whose directory the daemon's user cannot write is
        // refused by a write and by a removal with the store and the
        // directory named. The superuser writes it whatever its mode.

        set(&state, &provisioning, &stored("mounted", "token"), "t").unwrap();

        let superuser = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&dir).unwrap()) == 0;

        if !superuser {
            use std::os::unix::fs::PermissionsExt as _;

            let mounted = dir.join("mounted");
            std::fs::set_permissions(&mounted, std::fs::Permissions::from_mode(0o500)).unwrap();

            let expected = format!(
                "secret mounted/token: the directory of the secret store mounted, {}, cannot \
                 be written by the daemon's user (Permission denied (os error 13)): Muru sets \
                 and removes values only in a directory that user can write",
                mounted.display()
            );

            for refused in [
                set(&state, &provisioning, &stored("mounted", "token"), "x").unwrap_err(),
                remove(&state, &provisioning, &stored("mounted", "token")).unwrap_err(),
            ] {
                assert_eq!(refused.code(), tonic::Code::FailedPrecondition);
                assert_eq!(refused.message(), expected);
            }

            std::fs::set_permissions(&mounted, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        // A listing of the store has the key with what reaches it, and
        // of the application the key its binding now names, unset.

        let keys = list(&state, &provisioning, &Scope::Store("site".to_owned())).unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].key, "../outside");
        assert_eq!(keys[0].has_value, Some(false));
        assert_eq!(keys[1].key, "shop.api_key");
        assert!(keys[1].uses.is_empty() && keys[1].set_unix_ms.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
