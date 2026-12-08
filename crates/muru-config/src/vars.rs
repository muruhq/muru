//! Named values (design specification sections 8.7.3 and 13.8, issue
//! 1042, ADR 0099): the values a project declares by name in
//! `[tool.muru.vars]`, what each way of running sets them to, and their
//! resolution, by reference, to text. A template names one as
//! `${var:NAME}`, wherever a template is read.
//!
//! A var's value is itself a template, of places and other vars alone
//! (`templates::Scope::VAR`), so it is the same for every process of a
//! release. It is no environment variable and holds no secret.
//!
//! What defines a name and the order names resolve in are
//! `crate::named`'s, which named places use too: this module says what
//! a var's value is, and reads the tables.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::templates::{Part, Scope, Template};

/// What the variable `muructl serve` sets a var with starts with: the
/// var's name in upper case follows.
pub const SERVE_VAR_VARIABLE_PREFIX: &str = "MURU_SERVE_VAR_";

/// The variable `muructl serve` sets a var with.
pub fn serve_variable(name: &str) -> String {
    format!("{SERVE_VAR_VARIABLE_PREFIX}{}", name.to_ascii_uppercase())
}

/// Check a name a project or a way of running gives a var: a lower-case
/// identifier.
pub fn check_name(name: &str) -> Result<(), String> {
    if !crate::named::identifier(name) {
        return Err(format!(
            "var {name:?}: a var's name is lower-case letters, digits and underscores, \
             starting with a letter"
        ));
    }

    Ok(())
}

/// A var a project declares, an entry of `[tool.muru.vars]`: its value
/// as a string, or a table, where `{}` declares a var with no value,
/// which every way of running must set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Declaration {
    /// The value: text in which `${place:NAME}` is a place's absolute
    /// path, `${var:NAME}` is another var, `${app:NAME}` is the
    /// application, by `name`, `release`, `revision` or `deployment`,
    /// and `$$` is a `$`.
    Value(String),
    /// The table form.
    Table(DeclarationTable),
}

/// The table form of a var's declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeclarationTable {
    /// The value: text in which `${place:NAME}` is a place's absolute
    /// path, `${var:NAME}` is another var, `${app:NAME}` is the
    /// application, by `name`, `release`, `revision` or `deployment`,
    /// and `$$` is a `$`. With none,
    /// the var must be set where the project runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

impl Declaration {
    /// The value, when the declaration gives one.
    pub fn default(&self) -> Option<&str> {
        match self {
            Self::Value(text) => Some(text),
            Self::Table(table) => table.default.as_deref(),
        }
    }
}

/// A var as one way of running has set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// The value, as written: a template.
    pub value: String,
    /// Where it was written, for a message.
    pub origin: String,
}

/// What one way of running sets, by var, each layer laid over the ones
/// before it.
pub type Settings = BTreeMap<String, Set>;

/// What a var's value is called in what refuses it.
fn subject(name: &str) -> String {
    format!("var {name}: the value")
}

/// Read the value `text` of the var `name`: a template that takes
/// places and other vars.
pub fn read(name: &str, text: &str) -> Result<Template, String> {
    Template::read(Scope::VAR, &subject(name), text)
}

/// Check the vars a project declares: each name, and the form of each
/// value.
pub fn check_declarations(declared: &BTreeMap<String, Declaration>) -> Result<(), String> {
    for (name, declaration) in declared {
        check_name(name)?;

        if let Some(value) = declaration.default() {
            read(name, value)?;
        }
    }

    Ok(())
}

/// Lay a table of values over `into`: each name and the form of each
/// value is checked, and a later layer's value replaces an earlier
/// one's. `origin` says where the table was written.
pub fn set(
    into: &mut Settings,
    table: &BTreeMap<String, String>,
    origin: &str,
) -> Result<(), String> {
    for (name, value) in table {
        let refused = |error: String| format!("{origin}: {error}");
        check_name(name).map_err(refused)?;
        read(name, value).map_err(refused)?;

        into.insert(
            name.clone(),
            Set {
                value: value.clone(),
                origin: origin.to_owned(),
            },
        );
    }

    Ok(())
}

/// What the vars of one release are resolved from: those the project
/// declares, what this way of running sets, the daemon's machine-wide
/// ones and what the release's templates use.
pub type Sources<'a> = crate::named::Sources<'a, Declaration, Set>;

/// Named values as a kind of name (`named::Kind`): a var's value is the
/// text its template makes.
pub struct VarKind<'a> {
    /// The absolute path of a place, given the var that names it and
    /// the place's reference, `NAME:`.
    place: &'a dyn Fn(&str, &str) -> Result<String, String>,
    /// Where a var with no value is set, given its name.
    how: &'a dyn Fn(&str) -> String,
}

/// The value in force: what a way of running set, else the declared
/// one.
fn definition<'a>(declared: Option<&'a Declaration>, set: Option<&'a Set>) -> Option<&'a str> {
    set.map(|set| set.value.as_str())
        .or_else(|| declared.and_then(Declaration::default))
}

impl crate::named::Kind for VarKind<'_> {
    type Declared = Declaration;
    type Bound = Set;
    type Value = String;

    const NOUN: &'static str = "var";
    const BOUND: &'static str = "set";
    const DECLARE: &'static str =
        "declare it in [tool.muru.vars], or set it where the project runs";

    fn has_default(declared: &Declaration) -> bool {
        declared.default().is_some()
    }

    fn refers(declared: Option<&Declaration>, set: Option<&Set>) -> Vec<String> {
        definition(declared, set)
            .map(crate::templates::vars_in)
            .unwrap_or_default()
    }

    fn value(
        &self,
        name: &str,
        declared: Option<&Declaration>,
        set: Option<&Set>,
        other: &mut dyn FnMut(&str) -> Result<String, String>,
    ) -> Result<String, String> {
        let Some(text) = definition(declared, set) else {
            return Err(format!(
                "var {name} has no value: set it with {}",
                (self.how)(name)
            ));
        };

        // What the var names of its application is left as written, to
        // be filled where the var is used (`fill`), so text and a
        // place's path are written as a template gives them.

        let mut value = String::new();

        for part in read(name, text)?.parts() {
            match part {
                Part::Text(text) => value.push_str(&crate::templates::literal(text)),
                Part::Place(place) => {
                    let path = (self.place)(name, &crate::places::env_place_reference(place))
                        .map_err(|error| format!("var {name}: {error}"))?;
                    value.push_str(&crate::templates::literal(&path));
                }
                Part::Var(var) => value.push_str(&other(var)?),
                Part::App(app) => value.push_str(&format!("${{app:{app}}}")),
                Part::Env(_) | Part::Own(..) => {
                    return Err(format!(
                        "{} {text:?} has a reference a var does not take",
                        subject(name)
                    ));
                }
            }
        }

        Ok(value)
    }
}

/// The value of the var `name` for one application (issue 1246): what
/// `resolve` left of it, with each `${app:NAME}` filled from `app`. With
/// no application, a var that names one has no value.
pub fn fill(
    name: &str,
    resolved: &str,
    app: Option<&crate::templates::App>,
) -> Result<String, String> {
    Template::read(Scope::APP, &subject(name), resolved)?.value(|part| match (part, app) {
        (Part::App(of), Some(app)) => Ok(app.value(of).unwrap_or_default().to_owned()),
        _ => Err(format!(
            "var {name} names its application, and no application is known here"
        )),
    })
}

/// Resolve the vars of one release (issue 1042): what is set replaces
/// the declared values, then each var resolves what it refers to, in
/// any order, to text in which a `$` is written `$$` and what the var
/// names of its application is still `${app:NAME}`: `fill` gives the
/// value for one application. `place` gives a place's absolute path for the
/// var that names it and its reference, and `how` says where a var with
/// no value is set, given its name. Refused, saying which var and why: one with no value, a
/// reference to a var or a place that is not there, a cycle and, when
/// `refuse_unused` asks, a var that is set and that nothing declares or
/// uses. The order and the refusals are `named::resolve`'s.
pub fn resolve(
    sources: &Sources<'_>,
    place: &dyn Fn(&str, &str) -> Result<String, String>,
    how: &dyn Fn(&str) -> String,
) -> Result<BTreeMap<String, String>, String> {
    check_declarations(sources.declared)?;

    crate::named::resolve(&VarKind { place, how }, sources)
}

/// The places the vars of one release name, each with the var that
/// does, for a message: `("var workers_dir", "data")`. These are the
/// places of the values in force of the vars the release reaches, found
/// by resolving them with every place as nothing, so a place a var uses
/// is the release's as one a setting uses is, and what `resolve` would
/// refuse is refused here.
pub fn places(
    sources: &Sources<'_>,
    how: &dyn Fn(&str) -> String,
) -> Result<Vec<(String, String)>, String> {
    let found = std::cell::RefCell::new(Vec::new());

    resolve(
        sources,
        &|name, reference| {
            found.borrow_mut().push((
                format!("var {name}"),
                reference.trim_end_matches(':').to_owned(),
            ));

            Ok(String::new())
        },
        how,
    )?;

    Ok(found.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Declaration> {
        entries
            .iter()
            .map(|(name, value)| {
                let declaration = match value {
                    Some(value) => Declaration::Value((*value).to_owned()),
                    None => Declaration::Table(DeclarationTable::default()),
                };

                ((*name).to_owned(), declaration)
            })
            .collect()
    }

    fn settings(layers: &[(&str, &[(&str, &str)])]) -> Result<Settings, String> {
        let mut into = Settings::new();

        for (origin, table) in layers {
            let table = table
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            set(&mut into, &table, origin)?;
        }

        Ok(into)
    }

    /// Resolve where a place's path is its name under `/places`, and a
    /// var with no value is set with `--var`.
    fn resolved(
        declared: &BTreeMap<String, Declaration>,
        set: &Settings,
        used: &[(&str, &str)],
    ) -> Result<BTreeMap<String, String>, String> {
        let used: Vec<(String, String)> = used
            .iter()
            .map(|(setting, name)| ((*setting).to_owned(), (*name).to_owned()))
            .collect();

        resolve(
            &Sources {
                declared,
                bound: set,
                shared: None,
                used: &used,
                refuse_unused: true,
            },
            &|_, place| match place {
                "nowhere:" => Err("place \"nowhere\" is not declared".to_owned()),
                place => Ok(format!("/places/{}", place.trim_end_matches(':'))),
            },
            &|name| format!("--var {name}=VALUE"),
        )
    }

    #[test]
    fn a_declaration_is_a_value_or_a_table_and_its_value_a_template() {
        let table: BTreeMap<String, Declaration> =
            toml::from_str("queue = 'shop-default'\nbroker = {}\nlevel = { default = 'info' }\n")
                .unwrap();

        assert_eq!(table["queue"].default(), Some("shop-default"));
        assert_eq!(table["broker"].default(), None);
        assert_eq!(table["level"].default(), Some("info"));
        assert!(toml::from_str::<BTreeMap<String, Declaration>>("x = { create = 'dir' }").is_err());
        assert!(check_declarations(&table).is_ok());

        // A value takes places and vars, and nothing of an environment
        // or of one process.

        for (name, value, why) in [
            ("Queue", "x", "a var's name is lower-case letters"),
            (
                "x",
                "${env:HOME}",
                "none of ${place:NAME}, ${var:NAME} and ${app:NAME}",
            ),
            ("x", "${input:day}", "which belongs in the run and env"),
            ("x", "${service:index}", "which belongs in a service's"),
            ("x", "cost $5", "begins no reference"),
        ] {
            let error = check_declarations(&declared(&[(name, Some(value))])).unwrap_err();
            assert!(error.contains(why), "{error}");
        }

        let error = check_declarations(&declared(&[("x", Some("a${env:B}"))])).unwrap_err();
        assert!(
            error.starts_with("var x: the value \"a${env:B}\" has ${env:B}"),
            "{error}"
        );
    }

    #[test]
    fn vars_resolve_by_reference_from_places_and_other_vars() {
        let declared = declared(&[
            ("error_queue", Some("${var:queue}-errors")),
            ("queue", Some("shop-default")),
            ("workers_dir", Some("${place:data}/workers/${var:queue}")),
            ("price", Some("$$5")),
            ("empty", Some("")),
            ("prefix", Some("${app:name}:${var:price}:${app:release}")),
        ]);
        let values = resolved(&declared, &Settings::new(), &[]).unwrap();

        assert_eq!(values["error_queue"], "shop-default-errors");
        assert_eq!(values["workers_dir"], "/places/data/workers/shop-default");
        assert_eq!(values["empty"], "");

        // What is resolved is text in which a dollar sign is still
        // doubled and the application still a reference (issue 1246):
        // filling it for one application gives the value, and a var
        // that names its application has none where there is none.

        assert_eq!(values["price"], "$$5");
        assert_eq!(fill("price", &values["price"], None).unwrap(), "$5");
        assert_eq!(values["prefix"], "${app:name}:$$5:${app:release}");

        let app = crate::templates::App {
            name: "shop".to_owned(),
            release: "r3".to_owned(),
            ..crate::templates::App::default()
        };
        assert_eq!(
            fill("prefix", &values["prefix"], Some(&app)).unwrap(),
            "shop:$5:r3"
        );
        assert_eq!(
            fill("prefix", &values["prefix"], None).unwrap_err(),
            "var prefix names its application, and no application is known here"
        );

        // The places the values in force name, of the vars the release
        // reaches.

        let set = settings(&[("--var", &[("empty", "${place:scratch}")])]).unwrap();
        let used = [("env X".to_owned(), "empty".to_owned())];

        let named = places(
            &Sources {
                declared: &declared,
                bound: &set,
                shared: None,
                used: &used,
                refuse_unused: true,
            },
            &|_| String::new(),
        );
        assert_eq!(
            named.unwrap(),
            [
                ("var empty".to_owned(), "scratch".to_owned()),
                ("var workers_dir".to_owned(), "data".to_owned()),
            ]
        );

        // A cycle names its chain, and a var that refers to itself is
        // one.

        let cycle = declared_cycle();
        assert_eq!(
            resolved(&cycle, &Settings::new(), &[]).unwrap_err(),
            "var a refers to itself: a -> b -> c -> a"
        );
        assert_eq!(
            resolved(&declared_self(), &Settings::new(), &[]).unwrap_err(),
            "var a refers to itself: a -> a"
        );
    }

    fn declared_cycle() -> BTreeMap<String, Declaration> {
        declared(&[
            ("a", Some("${var:b}")),
            ("b", Some("x${var:c}")),
            ("c", Some("${var:a}")),
        ])
    }

    fn declared_self() -> BTreeMap<String, Declaration> {
        declared(&[("a", Some("${var:a}/more"))])
    }

    #[test]
    fn what_is_set_replaces_what_is_declared_each_layer_over_the_one_before() {
        let declared = declared(&[
            ("queue", Some("shop-default")),
            ("error_queue", Some("${var:queue}-errors")),
            ("broker", None),
        ]);
        let set = settings(&[
            (
                "[tool.muru.run.vars]",
                &[("broker", "redis://a"), ("queue", "run")],
            ),
            ("[vars] in muru.local.toml", &[("broker", "redis://b")]),
            ("--var", &[("queue", "${var:broker}/flag")]),
        ])
        .unwrap();
        let values = resolved(&declared, &set, &[]).unwrap();

        assert_eq!(values["broker"], "redis://b");
        assert_eq!(values["queue"], "redis://b/flag");
        assert_eq!(values["error_queue"], "redis://b/flag-errors");
        assert_eq!(set["broker"].origin, "[vars] in muru.local.toml");

        // A layer's value is checked as a declared one is, with where it
        // was written.

        assert_eq!(
            settings(&[("--var", &[("queue", "${env:Q}")])]).unwrap_err(),
            "--var: var queue: the value \"${env:Q}\" has ${env:Q}, which is none of \
             ${place:NAME}, ${var:NAME} and ${app:NAME}, at character 1"
        );
        assert!(
            settings(&[("MURU_SERVE_VAR_NAME", &[("2x", "v")])])
                .unwrap_err()
                .starts_with("MURU_SERVE_VAR_NAME: var \"2x\": a var's name")
        );
        assert_eq!(serve_variable("queue"), "MURU_SERVE_VAR_QUEUE");
    }

    #[test]
    fn a_var_with_no_value_an_unknown_one_and_an_unused_one_are_refused() {
        let declared = declared(&[("queue", Some("shop")), ("broker", None)]);
        let broker = settings(&[("--var", &[("broker", "redis://b")])]).unwrap();

        assert_eq!(
            resolved(&declared, &Settings::new(), &[]).unwrap_err(),
            "var broker has no value: set it with --var broker=VALUE"
        );

        // A template that names a var nothing declares or sets says so
        // by the setting, with the closest name.

        assert_eq!(
            resolved(&declared, &broker, &[("env CELERY_QUEUE", "queu")]).unwrap_err(),
            "env CELERY_QUEUE: var \"queu\" is not declared; did you mean \"queue\"?"
        );
        assert_eq!(
            resolved(&declared, &broker, &[("command worker: run", "level")]).unwrap_err(),
            "command worker: run: var \"level\" is not declared; declare it in \
             [tool.muru.vars], or set it where the project runs"
        );

        // So does a var's own value, and a place it names that is not
        // there.

        let refers = settings(&[("--var", &[("broker", "${var:brokr}"), ("queue", "q")])]).unwrap();
        assert_eq!(
            resolved(&declared, &refers, &[]).unwrap_err(),
            "var broker: var \"brokr\" is not declared; did you mean \"broker\"?"
        );

        let nowhere = settings(&[("--var", &[("broker", "${place:nowhere}/x")])]).unwrap();
        assert_eq!(
            resolved(&declared, &nowhere, &[]).unwrap_err(),
            "var broker: place \"nowhere\" is not declared"
        );

        // What is set and neither declared nor used is refused with the
        // closest declared name; a template that uses it, or another
        // var's value, makes it used.

        let extra = settings(&[("--var", &[("broker", "b"), ("brokr", "x")])]).unwrap();
        assert_eq!(
            resolved(&declared, &extra, &[]).unwrap_err(),
            "var \"brokr\" is set but nothing declares or uses it; did you mean \"broker\"?"
        );
        assert!(resolved(&declared, &extra, &[("env X", "brokr")]).is_ok());

        let through =
            settings(&[("--var", &[("broker", "${var:brokr}"), ("brokr", "x")])]).unwrap();
        assert_eq!(resolved(&declared, &through, &[]).unwrap()["broker"], "x");
    }

    #[test]
    fn a_machine_wide_var_is_a_releases_only_where_something_reaches_it() {
        let declared = declared(&[("queue", None), ("level", Some("info"))]);
        let shared = settings(&[(
            "[vars]",
            &[("queue", "node"), ("level", "debug"), ("other", "o")],
        )])
        .unwrap();
        let app = settings(&[("[app.shop.vars]", &[("level", "warn")])]).unwrap();

        let values = resolve(
            &Sources {
                declared: &declared,
                bound: &app,
                shared: Some(&shared),
                used: &[],
                refuse_unused: false,
            },
            &|_, _| Err("no place".to_owned()),
            &|_| String::new(),
        )
        .unwrap();

        assert_eq!(
            values.into_iter().collect::<Vec<_>>(),
            [
                ("level".to_owned(), "warn".to_owned()),
                ("queue".to_owned(), "node".to_owned()),
            ]
        );

        // What an apply checks an application's table with.

        type Vars<'a> = VarKind<'a>;
        let given = |name: &str| app.contains_key(name);

        assert_eq!(
            crate::named::needed::<Vars<'_>>(&declared, &[], &given),
            Some(crate::named::Need::Unset("queue".to_owned()))
        );
        assert_eq!(
            crate::named::needed::<Vars<'_>>(
                &declared,
                &[("env X".to_owned(), "nope".to_owned())],
                &|_| true
            ),
            None
        );
        assert_eq!(
            crate::named::first_unused::<Vars<'_>>(&app, &[&declared], std::iter::empty()),
            None
        );
        assert_eq!(
            crate::named::first_unused::<Vars<'_>>(&shared, &[&declared], std::iter::empty()),
            Some("var \"other\" is set but nothing declares or uses it".to_owned())
        );
    }
}
