//! Templates (sections 8.7.1 to 8.7.3, ADRs 0097, 0098 and 0099, issues
//! 1031, 1039 and 1042): the one reading of a text with references in
//! it, wherever configuration has one. A reference is typed,
//! `${KIND:NAME}`: `${place:NAME}` is a place's absolute path, with a
//! directory in it written as text after the reference, `${env:NAME}`
//! is another variable of the environment the process starts with,
//! `${var:NAME}` is a value the project declares by name,
//! `${app:NAME}` is the application the template is filled for (`App`,
//! issue 1246), and each kind of configuration has a prefix of its own
//! (`Kind`) for what only it knows: a command's inputs, a service's
//! instance, a managed server's address, a secret store's key. `$$` is a
//! dollar sign and any other `$` is refused. Braces mean nothing by
//! themselves.
//!
//! A value of an `env` table is a template only when it is written as
//! `{ template = "..." }`; a string there is never read as one. Every
//! argument of a command line is a template, since a list of strings has
//! no table form, and so is the value of a var. Where a text is
//! (`Scope`) says which references it takes.

use std::collections::{BTreeMap, BTreeSet};

/// What a reference with a prefix of its own names: a value only one
/// kind of configuration has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `${input:NAME}`: an input of a declared command.
    Input,
    /// `${service:index}` and `${service:run_dir}`: an instance of a
    /// service.
    Service,
    /// `${server:bind}`, `${server:socket}`, `${server:port}` and
    /// `${server:index}`: an instance of a managed HTTP server.
    Server,
    /// `${store:key}`: the key an exec secret store is asked for.
    Store,
    /// `${secret:name}`: the name of the secret the key of the daemon's
    /// `[secrets.default]` is made for (issue 1245).
    Secret,
}

impl Kind {
    const ALL: [Kind; 5] = [
        Kind::Input,
        Kind::Service,
        Kind::Server,
        Kind::Store,
        Kind::Secret,
    ];

    /// The prefix, as it is written before the colon.
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Input => "input",
            Kind::Service => "service",
            Kind::Server => "server",
            Kind::Store => "store",
            Kind::Secret => "secret",
        }
    }

    /// The names the prefix takes; none where it takes any name, as an
    /// input's is whatever its command declares.
    pub fn names(self) -> Option<&'static [&'static str]> {
        match self {
            Kind::Input => None,
            Kind::Service => Some(&["index", "run_dir"]),
            Kind::Server => Some(&["bind", "socket", "port", "index"]),
            Kind::Store => Some(&["key"]),
            Kind::Secret => Some(&["name"]),
        }
    }

    /// Where a reference with the prefix belongs, for one found
    /// elsewhere.
    fn belongs(self) -> &'static str {
        match self {
            Kind::Input => "the run and env of a command that declares the input",
            Kind::Service => "a service's command, env, readiness and liveness",
            Kind::Server => "the command of a managed HTTP server's release",
            Kind::Store => "the command of an exec secret store",
            Kind::Secret => "the key of the daemon's [secrets.default]",
        }
    }

    /// The references the prefix gives, as they are written.
    fn forms(self) -> Vec<String> {
        match self.names() {
            Some(names) => names
                .iter()
                .map(|name| format!("${{{}:{name}}}", self.prefix()))
                .collect(),
            None => vec![format!("${{{}:NAME}}", self.prefix())],
        }
    }
}

/// The application a template is filled for (issue 1246): what
/// `${app:NAME}` stands for, wherever a template is filled for one
/// application. The values are those of the release being started, so
/// a restart of the same release gives the same ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct App {
    /// `${app:name}`: the application's name, as `MURU_APP`.
    pub name: String,
    /// `${app:release}`: the release, as `MURU_RELEASE`.
    pub release: String,
    /// `${app:revision}`: the commit the release came from, its
    /// metadata's `commit`; empty when none is known.
    pub revision: String,
    /// `${app:deployment}`: the deployment that owns the application,
    /// which is the application's own name where there are no
    /// deployments.
    pub deployment: String,
}

impl App {
    /// The names `${app:NAME}` takes.
    pub const NAMES: [&'static str; 4] = ["name", "release", "revision", "deployment"];

    /// What `${app:NAME}` stands for; none for a name that is not one
    /// of `NAMES`.
    pub fn value(&self, name: &str) -> Option<&str> {
        match name {
            "name" => Some(&self.name),
            "release" => Some(&self.release),
            "revision" => Some(&self.revision),
            "deployment" => Some(&self.deployment),
            _ => None,
        }
    }

    /// The references to `names`, as they are written, for one that is
    /// none of them.
    fn forms(names: &[&str]) -> String {
        let forms: Vec<String> = names
            .iter()
            .map(|name| format!("${{app:{name}}}"))
            .collect();

        match forms.as_slice() {
            [first @ .., last] if !first.is_empty() => {
                format!("{} or {last}", first.join(", "))
            }
            _ => forms.concat(),
        }
    }
}

/// Where a template is, which says what references it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    /// The prefix of its own, where it has one.
    own: Option<Kind>,
    /// Whether it takes what a project names: places and vars.
    named: bool,
    /// Whether it takes the variables of an environment.
    env: bool,
    /// What it takes of the application it is filled for, of
    /// `App::NAMES`: nothing where it is filled for none.
    app: &'static [&'static str],
    /// Whether it takes every prefix: for reading what was checked where
    /// it was written.
    any: bool,
}

impl Scope {
    /// An `env` table of a release, an application or a project: places,
    /// vars, variables and the application.
    pub const ENV: Scope = Scope::of(None, true, true, &App::NAMES);

    /// A declared command's `run` and `env`: its inputs too.
    pub const COMMAND: Scope = Scope::of(Some(Kind::Input), true, true, &App::NAMES);

    /// A service's `command`, `env`, `readiness` and `liveness`: its
    /// instance's index and directory too.
    pub const SERVICE: Scope = Scope::of(Some(Kind::Service), true, true, &App::NAMES);

    /// A managed HTTP server release's `command`: its instance's address
    /// and index too.
    pub const SERVER: Scope = Scope::of(Some(Kind::Server), true, true, &App::NAMES);

    /// An exec secret store's `command`: the key and nothing else, since
    /// the daemon runs it with no release, no environment of one and no
    /// application.
    pub const STORE: Scope = Scope::of(Some(Kind::Store), false, false, &[]);

    /// The value of a var (section 8.7.3): places, other vars and the
    /// application, and no variable and nothing of one process, so that
    /// it has one value for the release.
    pub const VAR: Scope = Scope::of(None, true, false, &App::NAMES);

    /// What is left of a var's value once its places and the vars it
    /// names are filled (`vars::resolve`): the application alone, which
    /// is filled where the var is used (`vars::fill`).
    pub const APP: Scope = Scope::of(None, false, false, &App::NAMES);

    /// The key of the daemon's `[secrets.default]` (issue 1245): the
    /// secret's name and the application's, and nothing else. A key is
    /// found for an application before any release of it exists, so it
    /// takes nothing of a release.
    pub const SECRET_KEY: Scope = Scope::of(Some(Kind::Secret), false, false, &["name"]);

    /// Any reference at all: for reading a template that was checked
    /// where it was written, to find what it names.
    pub const ANY: Scope = Scope {
        own: None,
        named: true,
        env: true,
        app: &App::NAMES,
        any: true,
    };

    const fn of(own: Option<Kind>, named: bool, env: bool, app: &'static [&'static str]) -> Self {
        Self {
            own,
            named,
            env,
            app,
            any: false,
        }
    }

    /// Whether a reference with the prefix of `kind` is taken here.
    fn takes(self, kind: Kind) -> bool {
        self.any || self.own == Some(kind)
    }

    /// The references taken here, as a phrase for one that is none of
    /// them.
    fn forms(self) -> String {
        let mut forms: Vec<String> = Vec::new();

        if self.named {
            forms.push("${place:NAME}".to_owned());
        }

        if self.env {
            forms.push("${env:NAME}".to_owned());
        }

        if self.named {
            forms.push("${var:NAME}".to_owned());
        }

        if self.app.len() == App::NAMES.len() {
            forms.push("${app:NAME}".to_owned());
        } else {
            forms.extend(self.app.iter().map(|name| format!("${{app:{name}}}")));
        }

        if let Some(kind) = self.own {
            forms.extend(kind.forms());
        }

        match forms.as_slice() {
            [one] => format!("is not {one}"),
            [one, other] => format!("is neither {one} nor {other}"),
            [first @ .., last] => format!("is none of {} and {last}", first.join(", ")),
            [] => "is no reference".to_owned(),
        }
    }
}

/// One piece of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Text given as it is.
    Text(String),
    /// A place, by its name.
    Place(String),
    /// Another variable, by its name.
    Env(String),
    /// A var, a value the project declares by name, by its name.
    Var(String),
    /// The application the template is filled for, by which of
    /// `App::NAMES` is meant.
    App(String),
    /// A value of the configuration the template is in, by its prefix
    /// and name: an input, an instance's index, a server's address.
    Own(Kind, String),
}

/// A template, read into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    text: String,
    parts: Vec<Part>,
}

impl Template {
    /// Read the template `text`, which is in `scope`. `subject` says
    /// what it is in what refuses it, as `env NAME: the template` or
    /// `command: the argument`. Refused, with the subject, the template
    /// and where in it: a `$` that begins no reference, a reference that
    /// is not closed, one the scope does not take, with where it belongs
    /// when it is another's, a name that is not one, and a secret, which
    /// a template never takes.
    pub fn read(scope: Scope, subject: &str, text: &str) -> Result<Self, String> {
        let refused = |at: usize, why: String| {
            format!(
                "{subject} {text:?} {why} at character {}",
                text[..at].chars().count() + 1
            )
        };

        let mut parts: Vec<Part> = Vec::new();
        let mut literal = String::new();
        let mut rest = text;

        while let Some(found) = rest.find('$') {
            let at = text.len() - rest.len() + found;
            literal.push_str(&rest[..found]);
            let tail = &rest[found + 1..];

            if let Some(after) = tail.strip_prefix('$') {
                literal.push('$');
                rest = after;
                continue;
            }

            let Some(inside) = tail.strip_prefix('{') else {
                return Err(refused(
                    at,
                    "has a $ that begins no reference (write $$ for a dollar sign)".to_owned(),
                ));
            };

            let Some(end) = inside.find('}') else {
                return Err(refused(at, "has a ${ that is not closed".to_owned()));
            };

            let reference = &inside[..end];
            let (prefix, name) = reference.split_once(':').unwrap_or((reference, ""));
            let kind = Kind::ALL.into_iter().find(|kind| kind.prefix() == prefix);

            let part = match (prefix, kind) {
                ("place", _) if scope.named => {
                    // A place is named and nothing more: a directory in
                    // it is text after the reference.

                    if !crate::places::is_name(name) {
                        return Err(refused(
                            at,
                            format!(
                                "names no place with ${{{reference}}} ({name:?} is not a place's \
                                 name)"
                            ),
                        ));
                    }

                    crate::check_env_place("", name).map_err(|error| {
                        let error = error.strip_prefix("env : ").unwrap_or(&error);

                        refused(
                            at,
                            format!("names no place with ${{{reference}}} ({error})"),
                        )
                    })?;

                    Part::Place(name.to_owned())
                }
                ("env", _) if scope.env && crate::valid_env_name(name) => {
                    Part::Env(name.to_owned())
                }
                ("env", _) if scope.env => {
                    return Err(refused(
                        at,
                        format!("refers to {name:?}, which is not a variable name,"),
                    ));
                }
                ("var", _) if scope.named && crate::named::identifier(name) => {
                    Part::Var(name.to_owned())
                }
                ("var", _) if scope.named => {
                    return Err(refused(
                        at,
                        format!(
                            "names no var with ${{{reference}}} ({name:?} is not a var's name)"
                        ),
                    ));
                }
                ("app", _) if scope.app.contains(&name) => Part::App(name.to_owned()),
                ("app", _) if !scope.app.is_empty() => {
                    return Err(refused(
                        at,
                        format!(
                            "has ${{{reference}}}, which is not {},",
                            App::forms(scope.app)
                        ),
                    ));
                }
                ("app", _) => {
                    return Err(refused(
                        at,
                        format!(
                            "has ${{{reference}}}, which belongs in a template that is filled \
                             for one application,"
                        ),
                    ));
                }
                ("secret", _) if !scope.takes(Kind::Secret) => {
                    return Err(refused(
                        at,
                        format!(
                            "refers to a secret with ${{{reference}}}, which a template never \
                             takes (give the whole value as one secret)"
                        ),
                    ));
                }
                (_, Some(kind)) if scope.takes(kind) => {
                    let known = match kind.names() {
                        Some(names) => names.contains(&name),
                        None => crate::valid_env_name(name),
                    };

                    if !known {
                        return Err(refused(
                            at,
                            format!(
                                "has ${{{reference}}}, which is not {},",
                                kind.forms().join(" or ")
                            ),
                        ));
                    }

                    Part::Own(kind, name.to_owned())
                }
                (_, Some(kind)) => {
                    return Err(refused(
                        at,
                        format!("has ${{{reference}}}, which belongs in {},", kind.belongs()),
                    ));
                }
                _ => {
                    return Err(refused(
                        at,
                        format!("has ${{{reference}}}, which {},", scope.forms()),
                    ));
                }
            };

            if !literal.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut literal)));
            }

            parts.push(part);
            rest = &inside[end + 1..];
        }

        literal.push_str(rest);

        if !literal.is_empty() {
            parts.push(Part::Text(literal));
        }

        Ok(Self {
            text: text.to_owned(),
            parts,
        })
    }

    /// The template as written.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Its parts, in order.
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// The places it names.
    pub fn places(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Place(place) => Some(place.as_str()),
            _ => None,
        })
    }

    /// The values of its own configuration it names, each by its prefix
    /// and name.
    pub fn own(&self) -> impl Iterator<Item = (Kind, &str)> {
        self.parts.iter().filter_map(|part| match part {
            Part::Own(kind, name) => Some((*kind, name.as_str())),
            _ => None,
        })
    }

    /// The variables it refers to.
    pub fn variables(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Env(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// The vars it names.
    pub fn vars(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Var(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// What it names of the application it is filled for, each one
    /// of `App::NAMES`.
    pub fn app(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::App(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// Whether it refers to the variable `variable`.
    pub fn refers_to(&self, variable: &str) -> bool {
        self.variables().any(|name| name == variable)
    }

    /// Its value: the text as it is, and what `reference` gives for each
    /// reference. This is the one place a template's parts are put
    /// together, for a variable and for an argument alike.
    pub fn value(
        &self,
        mut reference: impl FnMut(&Part) -> Result<String, String>,
    ) -> Result<String, String> {
        let mut value = String::new();

        for part in &self.parts {
            match part {
                Part::Text(text) => value.push_str(text),
                part => value.push_str(&reference(part)?),
            }
        }

        Ok(value)
    }
}

/// The places a text names when it is read as a template; none for a
/// text that is no template. This is how a setting's places are counted as used, for a
/// variable's template and for an argument of a command line alike.
pub fn places_in(text: &str) -> Vec<String> {
    Template::read(Scope::ANY, "", text)
        .map(|template| template.places().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// The vars a text names when it is read as a template; none for a text
/// that is no template. This is how a setting's vars are counted as
/// used, as its places are.
pub fn vars_in(text: &str) -> Vec<String> {
    Template::read(Scope::ANY, "", text)
        .map(|template| template.vars().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// What a text names of the application it is filled for when it is
/// read as a template, each one of `App::NAMES`; none for a text that
/// is no template.
pub fn app_in(text: &str) -> Vec<String> {
    Template::read(Scope::ANY, "", text)
        .map(|template| template.app().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// What a template of the variable `variable` of an `env` table is
/// called in what refuses it.
pub fn subject(variable: &str) -> String {
    format!("env {variable}: the template")
}

/// Whether the template `text` of `variable` refers to the variable
/// itself; a text that is no template refers to nothing.
pub fn refers_to_itself(variable: &str, text: &str) -> bool {
    Template::read(Scope::ANY, &subject(variable), text)
        .is_ok_and(|template| template.refers_to(variable))
}

/// What an `env` table gives a variable, as a template that refers to
/// the variable sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Declared {
    /// Text as written.
    Value(String),
    /// A place, as the reference `NAME:` or `NAME:SUBDIR`.
    Place(String),
    /// A template.
    Template(String),
    /// A value of the table's own configuration, by its prefix and name:
    /// a command's input.
    Own(Kind, String),
    /// A secret, which no template may refer to.
    Secret,
}

impl From<&crate::EnvValue> for Declared {
    fn from(value: &crate::EnvValue) -> Self {
        match value {
            crate::EnvValue::Plain(text) => Declared::Value(text.clone()),
            crate::EnvValue::Secret(_) => Declared::Secret,
            crate::EnvValue::Place(value) => {
                Declared::Place(crate::places::env_place_reference(&value.place))
            }
            crate::EnvValue::Template(value) => Declared::Template(value.template.clone()),
            crate::EnvValue::Input(value) => Declared::Own(Kind::Input, value.input.clone()),
        }
    }
}

/// What each variable of one `env` table is given, for `Resolver`: a
/// table is one level of the precedence, so each variable has one entry.
pub fn declared_of(table: &BTreeMap<String, crate::EnvValue>) -> BTreeMap<String, Vec<Declared>> {
    table
        .iter()
        .map(|(name, value)| (name.clone(), vec![Declared::from(value)]))
        .collect()
}

/// What the references of one piece of configuration stand for, apart
/// from other variables: the same for the templates of its `env` table
/// (`Resolver`) and for its command line (`arguments`).
#[derive(Clone, Copy)]
pub struct References<'a> {
    /// Where the templates are.
    pub scope: Scope,
    /// What gives a place its path and a var its value.
    pub names: &'a dyn Names,
    /// A value of the configuration's own, given its prefix and name,
    /// or why it has none, as a phrase that follows the template: `has
    /// ${input:who}, which names no input of the command`.
    pub own: &'a dyn Fn(Kind, &str) -> Result<String, String>,
    /// Whether a variable that an `env` table under this one sets is a
    /// secret there, which no template and no argument may refer to.
    pub secret: &'a dyn Fn(&str) -> bool,
}

/// The places, the vars and the secrets of one piece of configuration,
/// worked out once and kept by what resolves its templates again for
/// each process it starts: a service's and a managed server's instances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// The absolute path of each place the configuration names, by its
    /// reference, `NAME:` or `NAME:SUBDIR`.
    pub places: BTreeMap<String, String>,
    /// The value of each var the configuration names, by its name.
    pub vars: BTreeMap<String, String>,
    /// What the configuration names of its application, by which of
    /// `App::NAMES` it is.
    pub app: BTreeMap<String, String>,
    /// The variables whose values are secrets in the `env` tables under
    /// the configuration's own.
    pub secrets: BTreeSet<String>,
}

/// What gives the places and the vars a template names their values,
/// which a project declares and a way of running gives (sections 8.7.3
/// and 13.8), and what it names of its application. Each is given `by`, what names it: a variable, or the key
/// of a command line. Why one has no value is said of that variable, as
/// `env BY: the reason`, which `place_of_key` turns into a key's.
pub trait Names {
    /// The absolute path of a place, by its reference, `NAME:` or
    /// `NAME:SUBDIR`.
    fn place(&self, by: &str, reference: &str) -> Result<String, String>;

    /// The value of a var, by its name.
    fn var(&self, by: &str, name: &str) -> Result<String, String>;

    /// What `${app:NAME}` stands for, by which of `App::NAMES` it is.
    fn app(&self, by: &str, name: &str) -> Result<String, String>;
}

/// Why `${app:NAME}` has no value: nothing here is filled for one
/// application.
pub fn no_app(by: &str, name: &str) -> String {
    format!("env {by}: ${{app:{name}}} has no value here, where no application is known")
}

/// A place's path and a var's value from two functions, in that order.
impl<P, V> Names for (P, V)
where
    P: Fn(&str, &str) -> Result<String, String>,
    V: Fn(&str, &str) -> Result<String, String>,
{
    fn place(&self, by: &str, reference: &str) -> Result<String, String> {
        (self.0)(by, reference)
    }

    fn var(&self, by: &str, name: &str) -> Result<String, String> {
        (self.1)(by, name)
    }

    fn app(&self, by: &str, name: &str) -> Result<String, String> {
        Err(no_app(by, name))
    }
}

/// No place and no var: what `References` has as `names` where there
/// is no release to have one, as for an exec secret store's command.
pub struct NoNames;

impl Names for NoNames {
    fn place(&self, by: &str, reference: &str) -> Result<String, String> {
        Err(format!(
            "env {by}: the place {} has no path here",
            reference.trim_end_matches(':')
        ))
    }

    fn var(&self, by: &str, name: &str) -> Result<String, String> {
        Err(format!("env {by}: the var {name} has no value here"))
    }

    fn app(&self, by: &str, name: &str) -> Result<String, String> {
        Err(no_app(by, name))
    }
}

/// Every place and every var, as nothing: what a check of the form of
/// templates resolves them with, before any value is known.
struct AnyNames;

impl Names for AnyNames {
    fn place(&self, _by: &str, _reference: &str) -> Result<String, String> {
        Ok(String::new())
    }

    fn var(&self, _by: &str, _name: &str) -> Result<String, String> {
        Ok(String::new())
    }

    fn app(&self, _by: &str, _name: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// What was worked out once, for each later process: a name that was
/// not is said of what names it.
impl Names for Known {
    fn place(&self, by: &str, reference: &str) -> Result<String, String> {
        self.places.get(reference).cloned().ok_or_else(|| {
            format!(
                "env {by}: the place {} has no path here",
                reference.trim_end_matches(':')
            )
        })
    }

    fn var(&self, by: &str, name: &str) -> Result<String, String> {
        self.vars
            .get(name)
            .cloned()
            .ok_or_else(|| format!("env {by}: the var {name} has no value here"))
    }

    fn app(&self, by: &str, name: &str) -> Result<String, String> {
        self.app.get(name).cloned().ok_or_else(|| no_app(by, name))
    }
}

impl Known {
    /// Take the path of each place, the value of each var and what
    /// `template` names of its application from `names`, which is given `by`, the variable or the key
    /// of a command line the template is of. With `key`, `by` is a key,
    /// and a place with no path or a var with no value is refused under
    /// it.
    pub fn name(
        &mut self,
        by: &str,
        key: bool,
        template: &Template,
        names: &dyn Names,
    ) -> Result<(), String> {
        let refused = |error: String| match key {
            true => place_of_key(by, &error),
            false => error,
        };

        for name in template.places() {
            let reference = crate::places::env_place_reference(name);
            let path = names.place(by, &reference).map_err(refused)?;
            self.places.insert(reference, path);
        }

        for name in template.vars() {
            let value = names.var(by, name).map_err(refused)?;
            self.vars.insert(name.to_owned(), value);
        }

        for name in template.app() {
            let value = names.app(by, name).map_err(refused)?;
            self.app.insert(name.to_owned(), value);
        }

        Ok(())
    }

    /// Whether a table under the configuration's own makes the variable
    /// a secret, as `References` takes it.
    pub fn secret(&self, variable: &str) -> bool {
        self.secrets.contains(variable)
    }
}

/// A value of its own that nothing gives: what `References` has as `own`
/// where the scope has no prefix.
pub fn no_own(kind: Kind, name: &str) -> Result<String, String> {
    Err(format!(
        "has ${{{}:{name}}}, which has no value here",
        kind.prefix()
    ))
}

/// No variable is a secret: what `References` has as `secret` where no
/// `env` table is under the one being resolved.
pub fn no_secret(_variable: &str) -> bool {
    false
}

/// Resolves the templates of one environment. Each variable the `env`
/// tables set has its entries from the lowest in the precedence to the
/// highest, of which the last is the one in force; the entries below it
/// matter only to a template that refers to its own variable.
pub struct Resolver<'a> {
    /// The entries of each variable, lowest first.
    pub declared: &'a BTreeMap<String, Vec<Declared>>,
    /// The value the process starts with of a variable whose entry in
    /// force is not a template: what the tables give as text or as a
    /// place, what Muru sets and what the process inherits.
    pub other: &'a dyn Fn(&str) -> Option<String>,
    /// The value a variable has with no entry at all, for a template at
    /// the lowest level that refers to its own variable.
    pub inherited: &'a dyn Fn(&str) -> Option<String>,
    /// What the references that are no variables stand for.
    pub references: References<'a>,
}

impl Resolver<'_> {
    /// The value of each variable whose entry in force is a template,
    /// with why it has none: a reference to a variable that is not set,
    /// to a secret, or in a cycle, and a place that does not resolve.
    pub fn values(&self) -> Vec<(String, Result<String, String>)> {
        self.declared
            .iter()
            .filter(|(_, entries)| matches!(entries.last(), Some(Declared::Template(_))))
            .map(|(name, entries)| {
                (
                    name.clone(),
                    self.value(name, entries.len() - 1, &mut Vec::new()),
                )
            })
            .collect()
    }

    /// As `values`, refused at the first variable with none.
    pub fn resolve(&self) -> Result<Vec<(String, String)>, String> {
        self.values()
            .into_iter()
            .map(|(name, value)| value.map(|value| (name, value)))
            .collect()
    }

    /// The value of the entry of `name` at `level`, with the templates
    /// being resolved on the way to it in `chain`.
    fn value(
        &self,
        name: &str,
        level: usize,
        chain: &mut Vec<(String, usize)>,
    ) -> Result<String, String> {
        let text = match &self.declared[name][level] {
            Declared::Value(value) => return Ok(value.clone()),
            Declared::Place(place) => return self.references.names.place(name, place),
            Declared::Own(kind, own) => {
                return (self.references.own)(*kind, own)
                    .map_err(|why| format!("env {name}: its value {why}"));
            }
            Declared::Secret => return Err(format!("env {name}: a secret is not a template")),
            Declared::Template(text) => text,
        };

        if let Some(start) = chain
            .iter()
            .position(|(known, at)| known == name && *at == level)
        {
            let mut cycle: Vec<&str> = chain[start..]
                .iter()
                .map(|(known, _)| known.as_str())
                .collect();
            cycle.push(name);

            return Err(format!(
                "env {}: its template refers to itself through other templates: {}",
                cycle[0],
                cycle.join(" -> ")
            ));
        }

        let template = Template::read(self.references.scope, &subject(name), text)?;
        chain.push((name.to_owned(), level));

        let value = template.value(|part| match part {
            Part::Text(text) => Ok(text.clone()),
            Part::Place(place) => self
                .references
                .names
                .place(name, &crate::places::env_place_reference(place)),
            Part::Env(other) => self.referred(name, level, other, text, chain),
            Part::Var(var) => self.references.names.var(name, var),
            Part::App(app) => self.references.names.app(name, app),
            Part::Own(kind, own) => (self.references.own)(*kind, own)
                .map_err(|why| format!("{} {text:?} {why}", subject(name))),
        })?;

        chain.pop();
        Ok(value)
    }

    /// The value `${env:OTHER}` stands for in the template `text` of the
    /// entry of `name` at `level`.
    fn referred(
        &self,
        name: &str,
        level: usize,
        other: &str,
        text: &str,
        chain: &mut Vec<(String, usize)>,
    ) -> Result<String, String> {
        let refused = |why: &str| {
            format!("env {name}: the template {text:?} refers to ${{env:{other}}}, {why}")
        };
        let secret = || refused(SECRET);

        // Its own variable: the entry below this one, else what the
        // process inherits.

        if other == name {
            if level == 0 {
                if (self.references.secret)(name) {
                    return Err(secret());
                }

                return (self.inherited)(name).ok_or_else(|| {
                    refused(
                        "its own variable, which no env table below this one sets and the \
                         process does not inherit",
                    )
                });
            }

            if self.declared[name][level - 1] == Declared::Secret {
                return Err(secret());
            }

            return self.value(name, level - 1, chain);
        }

        // Another variable: its template's result, else the value the
        // process starts with.

        let entries = self.declared.get(other);

        match entries.and_then(|entries| entries.last()) {
            Some(Declared::Secret) => Err(secret()),
            Some(Declared::Template(_)) => {
                let top = entries.map_or(0, |entries| entries.len() - 1);
                self.value(other, top, chain)
            }
            None if (self.references.secret)(other) => Err(secret()),
            Some(Declared::Value(_) | Declared::Place(_) | Declared::Own(..)) | None => {
                (self.other)(other).ok_or_else(|| refused("which is not set"))
            }
        }
    }
}

/// Why a reference to a variable whose value is a secret is refused.
const SECRET: &str = "whose value is a secret; a template takes no secret, so give the whole \
                      value as one secret";

/// Check what can be known of an environment's templates before any
/// value is: the form of each template in force and of those it refers
/// to, that each takes only the references of `scope`, that none refers
/// to a secret and that none is in a cycle. A reference to a variable
/// that is not set is found when the environment is built, by
/// `Resolver`.
pub fn check(scope: Scope, declared: &BTreeMap<String, Vec<Declared>>) -> Result<(), String> {
    Resolver {
        declared,
        other: &|_| Some(String::new()),
        inherited: &|_| Some(String::new()),
        references: References {
            scope,
            names: &AnyNames,
            own: &|_, _| Ok(String::new()),
            secret: &no_secret,
        },
    }
    .resolve()
    .map(|_| ())
}

/// Resolve the templates of the variables `declared` gives over an
/// environment a process would otherwise start with: `values` are the
/// tables' other variables, already resolved, and `base` is everything
/// under them, in which a later entry replaces an earlier one. Answers
/// with `values` and each template's value after them.
///
/// This is how one more table is laid over an environment that is
/// already built: a service's over its release's or its node's, and a
/// command's over its release's.
pub fn resolve_over(
    mut values: Vec<(String, String)>,
    declared: &BTreeMap<String, Vec<Declared>>,
    base: &[(String, String)],
    references: References<'_>,
) -> Result<Vec<(String, String)>, String> {
    let resolved = Resolver {
        declared,
        other: &|name| lookup(&values, name).or_else(|| lookup(base, name)),
        inherited: &|name| lookup(base, name),
        references,
    }
    .resolve()?;

    values.extend(resolved);
    Ok(values)
}

/// Check the form of a command line before any value is known: each
/// argument of `arguments`, the setting `key`, read as a template in
/// `scope`. Answers with the templates, for what a caller checks of its
/// own.
pub fn check_arguments(
    scope: Scope,
    key: &str,
    arguments: &[String],
) -> Result<Vec<Template>, String> {
    arguments
        .iter()
        .map(|argument| Template::read(scope, &format!("{key}: the argument"), argument))
        .collect()
}

/// A command line resolved (section 8.7.2): each argument of
/// `arguments`, the setting `key`, is a template with an `env`
/// template's rules. `${env:NAME}` is the variable in `env`, the
/// environment the process starts with before what is set for the one
/// process, in which a later entry replaces an earlier one. One that is
/// not set is refused, and so is one whose value is a secret, since a
/// command line can be read by others: `declared` are the entries of the
/// process's own `env` table, and `references` says which variables a
/// table under it makes a secret, as for `Resolver`.
pub fn arguments(
    key: &str,
    arguments: &[String],
    env: &[(String, String)],
    declared: &BTreeMap<String, Vec<Declared>>,
    references: References<'_>,
) -> Result<Vec<String>, String> {
    arguments
        .iter()
        .map(|argument| text(key, "the argument", argument, env, declared, references))
        .collect()
}

/// One text of the setting `key` resolved as an argument of a command
/// line is, for a text that is no argument but follows the same rules,
/// such as the address a service's readiness probes: `what` says what
/// the text is, as `the argument` or `the address`.
pub fn text(
    key: &str,
    what: &str,
    text: &str,
    env: &[(String, String)],
    declared: &BTreeMap<String, Vec<Declared>>,
    references: References<'_>,
) -> Result<String, String> {
    let subject = format!("{key}: {what}");
    let refused = |why: String| format!("{subject} {text:?} {why}");

    let secret = |name: &str| match declared.get(name).and_then(|entries| entries.last()) {
        Some(entry) => *entry == Declared::Secret,
        None => (references.secret)(name),
    };

    Template::read(references.scope, &subject, text)?.value(|part| match part {
        Part::Text(text) => Ok(text.clone()),
        Part::Place(place) => references
            .names
            .place(key, &crate::places::env_place_reference(place))
            .map_err(|error| place_of_key(key, &error)),
        Part::Env(name) if secret(name) => Err(refused(format!(
            "refers to ${{env:{name}}}, whose value is a secret; no secret goes on a command \
             line, which others can read, so the process takes it from its environment"
        ))),
        Part::Env(name) => lookup(env, name)
            .ok_or_else(|| refused(format!("refers to ${{env:{name}}}, which is not set"))),
        Part::Var(name) => references
            .names
            .var(key, name)
            .map_err(|error| place_of_key(key, &error)),
        Part::App(name) => references
            .names
            .app(key, name)
            .map_err(|error| place_of_key(key, &error)),
        Part::Own(kind, name) => (references.own)(*kind, name).map_err(refused),
    })
}

/// Why a place has no path or a var no value, for one named under the
/// key `key` of a table and not by a variable: what gives a place's path
/// says so of the variable it is given, which for a command line is the
/// key.
pub fn place_of_key(key: &str, error: &str) -> String {
    let error = error.strip_prefix(&format!("env {key}: ")).unwrap_or(error);

    format!("{key}: {error}")
}

/// A text that is to be given as it is, written as a template: each `$`
/// doubled.
pub fn literal(text: &str) -> String {
    text.replace('$', "$$")
}

/// The value of `name` in a list of variables where a later entry
/// replaces an earlier one.
pub fn lookup(variables: &[(String, String)], name: &str) -> Option<String> {
    variables
        .iter()
        .rev()
        .find(|(known, _)| known == name)
        .map(|(_, value)| value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stacks(entries: &[(&str, &[Declared])]) -> BTreeMap<String, Vec<Declared>> {
        entries
            .iter()
            .map(|(name, entries)| ((*name).to_owned(), entries.to_vec()))
            .collect()
    }

    /// Read a template of the variable `X` of an `env` table that has
    /// no prefix of its own.
    fn parse(text: &str) -> Result<Template, String> {
        Template::read(Scope::ENV, &subject("X"), text)
    }

    fn template(text: &str) -> Declared {
        Declared::Template(text.to_owned())
    }

    fn value(text: &str) -> Declared {
        Declared::Value(text.to_owned())
    }

    /// Resolve against an environment where `SITE_HOST` and `PATH` are
    /// set, and a place's path is its reference under `/places`.
    fn resolve(
        declared: &BTreeMap<String, Vec<Declared>>,
    ) -> Result<Vec<(String, String)>, String> {
        let base = vec![
            ("SITE_HOST".to_owned(), "shop.example.com".to_owned()),
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("EMPTY".to_owned(), String::new()),
        ];

        let values: Vec<(String, String)> = declared
            .iter()
            .filter_map(|(name, entries)| match entries.last() {
                Some(Declared::Value(value)) => Some((name.clone(), value.clone())),
                _ => None,
            })
            .collect();

        resolve_over(values, declared, &base, references(Scope::ENV))
    }

    /// A place's path is its reference under `/places` and a var's
    /// value its name in angle brackets.
    struct Plain;

    impl Names for Plain {
        fn place(&self, _by: &str, place: &str) -> Result<String, String> {
            Ok(format!(
                "/places/{}",
                place.trim_end_matches(':').replace(':', "/")
            ))
        }

        fn var(&self, _by: &str, name: &str) -> Result<String, String> {
            Ok(format!("<{name}>"))
        }

        fn app(&self, _by: &str, name: &str) -> Result<String, String> {
            Ok(format!("[{name}]"))
        }
    }

    /// Names as `Plain` gives them, a value of the configuration's own
    /// is its name in capitals, and `UNDER_KEY` is a secret of a table
    /// under the one resolved.
    fn references(scope: Scope) -> References<'static> {
        References {
            scope,
            names: &Plain,
            own: &|_, name| Ok(name.to_uppercase()),
            secret: &|name| name == "UNDER_KEY",
        }
    }

    fn value_of(resolved: &[(String, String)], name: &str) -> String {
        lookup(resolved, name).unwrap()
    }

    #[test]
    fn a_template_is_read_into_text_places_and_variables() {
        let template = parse("${place:models}/a$$b:${place:data}/hf:${env:PATH}").unwrap();

        assert_eq!(
            template.parts(),
            [
                Part::Place("models".to_owned()),
                Part::Text("/a$b:".to_owned()),
                Part::Place("data".to_owned()),
                Part::Text("/hf:".to_owned()),
                Part::Env("PATH".to_owned()),
            ]
        );
        assert_eq!(template.places().collect::<Vec<_>>(), ["models", "data"]);
        assert!(template.refers_to("PATH"));
        assert!(!template.refers_to("X"));
        assert!(refers_to_itself("PATH", "/opt/bin:${env:PATH}"));
        assert!(!refers_to_itself("PATH", "/opt/bin:$PATH"));
        assert_eq!(parse("").unwrap().parts(), []);
    }

    #[test]
    fn a_dollar_that_begins_no_reference_is_refused_with_where_it_is() {
        for (text, why, at) in [
            ("a$HOME", "begins no reference", 2),
            ("cost: 5$", "begins no reference", 8),
            ("${env:HOME", "is not closed", 1),
            (
                "x${HOME}",
                "which is none of ${place:NAME}, ${env:NAME}, ${var:NAME} and ${app:NAME}",
                2,
            ),
            (
                "${file:/etc/x}",
                "none of ${place:NAME}, ${env:NAME}, ${var:NAME} and ${app:NAME}",
                1,
            ),
            (
                "${}",
                "none of ${place:NAME}, ${env:NAME}, ${var:NAME} and ${app:NAME}",
                1,
            ),
            ("${var:Bad}", "(\"Bad\" is not a var's name)", 1),
            ("${var:}", "names no var with ${var:}", 1),
            (
                "${input:who}",
                "which belongs in the run and env of a command",
                1,
            ),
            (
                "a${service:index}",
                "which belongs in a service's command",
                2,
            ),
            ("${server:bind}", "a managed HTTP server's release", 1),
            ("${store:key}", "the command of an exec secret store", 1),
            ("${secret:name}", "which a template never takes", 1),
            ("${env:2X}", "not a variable name", 1),
            ("${env:}", "not a variable name", 1),
            ("${place:Bad Name}", "names no place", 1),
            ("${place:data:hf}", "(\"data:hf\" is not a place's name)", 1),
            (
                "${place:models:}",
                "names no place with ${place:models:}",
                1,
            ),
            ("é${secret:vault:key}", "which a template never takes", 2),
        ] {
            let error = parse(text).unwrap_err();

            assert!(error.starts_with("env X: the template "), "{error}");
            assert!(error.contains(why), "{error}");
            assert!(error.ends_with(&format!("at character {at}")), "{error}");
        }
    }

    #[test]
    fn each_scope_takes_its_own_prefix_and_braces_are_text() {
        let read = |scope: Scope, text: &str| Template::read(scope, "command: the argument", text);

        // Braces mean nothing by themselves, alone or doubled.

        assert_eq!(
            read(Scope::COMMAND, "{who} {{x}} }{").unwrap().parts(),
            [Part::Text("{who} {{x}} }{".to_owned())]
        );

        let template = read(
            Scope::COMMAND,
            "--to=${input:who}@${env:SITE_HOST} ${place:data}/out",
        )
        .unwrap();
        assert_eq!(template.own().collect::<Vec<_>>(), [(Kind::Input, "who")]);
        assert_eq!(template.variables().collect::<Vec<_>>(), ["SITE_HOST"]);

        for (scope, text) in [
            (Scope::SERVICE, "${service:index}${service:run_dir}"),
            (
                Scope::SERVER,
                "${server:bind}${server:socket}${server:port}${server:index}",
            ),
            (Scope::STORE, "${store:key}$$"),
        ] {
            assert!(read(scope, text).is_ok(), "{text}");
        }

        // A name the prefix does not have, and what a scope does not
        // take, each with what it does.

        for (scope, text, why) in [
            (
                Scope::SERVICE,
                "${service:port}",
                "which is not ${service:index} or ${service:run_dir},",
            ),
            (Scope::COMMAND, "${input:2x}", "which is not ${input:NAME},"),
            (
                Scope::COMMAND,
                "${nothing:x}",
                "which is none of ${place:NAME}, ${env:NAME}, ${var:NAME}, ${app:NAME} and \
                 ${input:NAME},",
            ),
            (Scope::STORE, "${env:HOME}", "which is not ${store:key},"),
            (Scope::STORE, "${place:data}", "which is not ${store:key},"),
            (Scope::STORE, "${var:queue}", "which is not ${store:key},"),
            (
                Scope::VAR,
                "${env:HOME}",
                "which is none of ${place:NAME}, ${var:NAME} and ${app:NAME},",
            ),
            (
                Scope::VAR,
                "${service:index}",
                "which belongs in a service's command",
            ),
            (
                Scope::STORE,
                "${input:who}",
                "which belongs in the run and env of a command",
            ),
            (Scope::SERVER, "$PORT", "begins no reference"),
        ] {
            let error = read(scope, text).unwrap_err();

            assert!(error.starts_with("command: the argument "), "{error}");
            assert!(error.contains(why), "{error}");
        }

        // What was checked where it was written is read whatever it
        // names.

        assert!(refers_to_itself("X", "${input:who}:${env:X}"));
    }

    #[test]
    fn a_command_line_takes_what_a_template_does_and_no_secret() {
        let env = vec![
            ("SITE_HOST".to_owned(), "shop.example.com".to_owned()),
            ("KEY".to_owned(), "hunter2".to_owned()),
            ("UNDER_KEY".to_owned(), "public".to_owned()),
            ("OVER_KEY".to_owned(), "hunter3".to_owned()),
        ];
        let declared = stacks(&[
            ("KEY", &[Declared::Secret]),
            ("UNDER_KEY", &[value("public")]),
        ]);
        let line = |argument: &str| {
            arguments(
                "run",
                &["report".to_owned(), argument.to_owned()],
                &env,
                &declared,
                references(Scope::COMMAND),
            )
        };

        assert_eq!(
            line("--out=${place:data}/out/${input:who}@${env:SITE_HOST} {who} $$").unwrap(),
            [
                "report",
                "--out=/places/data/out/WHO@shop.example.com {who} $"
            ]
        );

        // A var is taken by an argument and by a variable's template,
        // and one with no value is refused under what names it.

        assert_eq!(line("-Q=${var:queue}").unwrap()[1], "-Q=<queue>");

        let declared_var = stacks(&[("QUEUE", &[template("${var:queue}:${env:SITE_HOST}")])]);
        assert_eq!(
            value_of(&resolve(&declared_var).unwrap(), "QUEUE"),
            "<queue>:shop.example.com"
        );
        assert_eq!(vars_in("-Q=${var:queue}/${var:level}"), ["queue", "level"]);

        let no_var = |scope: Scope| References {
            names: &NoNames,
            ..references(scope)
        };
        assert_eq!(
            arguments(
                "run",
                &["${var:queue}".to_owned()],
                &env,
                &declared,
                no_var(Scope::COMMAND)
            )
            .unwrap_err(),
            "run: the var queue has no value here"
        );
        assert_eq!(
            resolve_over(Vec::new(), &declared_var, &[], no_var(Scope::ENV)).unwrap_err(),
            "env QUEUE: the var queue has no value here"
        );

        // A secret of the table itself, and of a table under it, is
        // refused without its value; the table's own text over a secret
        // under it is none.

        for (argument, value) in [("${env:KEY}", "hunter2"), ("${env:OVER_KEY}", "hunter3")] {
            let own = stacks(&[("KEY", &[Declared::Secret])]);
            let secret = |name: &str| name == "OVER_KEY";

            let error = arguments(
                "run",
                &[argument.to_owned()],
                &env,
                &own,
                References {
                    secret: &secret,
                    ..references(Scope::COMMAND)
                },
            )
            .unwrap_err();

            assert!(error.contains("whose value is a secret"), "{error}");
            assert!(!error.contains(value), "{error}");
        }

        assert_eq!(line("${env:UNDER_KEY}").unwrap()[1], "public");
        assert_eq!(
            line("${env:NOWHERE}").unwrap_err(),
            "run: the argument \"${env:NOWHERE}\" refers to ${env:NOWHERE}, which is not set"
        );

        // A place with no path is refused under the key.

        let error = text(
            "command",
            "the argument",
            "${place:models}",
            &env,
            &declared,
            References {
                names: &NoNames,
                ..references(Scope::SERVICE)
            },
        );
        assert_eq!(
            error.unwrap_err(),
            "command: the place models has no path here"
        );

        assert_eq!(literal("/opt/$x/bin"), "/opt/$$x/bin");
    }

    #[test]
    fn a_template_takes_the_values_of_its_own_configuration() {
        let declared = stacks(&[
            ("WHO", &[template("${input:who}@${env:SITE_HOST}")]),
            ("ROLE", &[Declared::Own(Kind::Input, "role".to_owned())]),
            ("BOTH", &[template("${env:WHO} as ${env:ROLE}")]),
        ]);

        // A variable that is an input's value has it among the values
        // already resolved.

        let resolved = resolve_over(
            vec![("ROLE".to_owned(), "staff".to_owned())],
            &declared,
            &[("SITE_HOST".to_owned(), "shop.example.com".to_owned())],
            references(Scope::COMMAND),
        )
        .unwrap();

        assert_eq!(value_of(&resolved, "WHO"), "WHO@shop.example.com");
        assert_eq!(value_of(&resolved, "BOTH"), "WHO@shop.example.com as staff");
        assert_eq!(check(Scope::COMMAND, &declared), Ok(()));

        // In a table that is not a command's the prefix is refused, and
        // a secret of a table under this one is no more a template's
        // than one of its own, its own variable's included.

        assert!(
            check(Scope::ENV, &declared)
                .unwrap_err()
                .contains("${input:who}, which belongs in the run and env of a command")
        );

        for declared in [
            stacks(&[("UNDER_KEY", &[template("k-${env:UNDER_KEY}")])]),
            stacks(&[("URL", &[template("db://${env:UNDER_KEY}@db")])]),
        ] {
            let base = [("UNDER_KEY".to_owned(), "hunter3".to_owned())];

            let error =
                resolve_over(Vec::new(), &declared, &base, references(Scope::ENV)).unwrap_err();

            assert!(error.contains("whose value is a secret"), "{error}");
            assert!(!error.contains("hunter3"), "{error}");
        }

        // What gives no value of its own says so.

        let error = resolve_over(
            Vec::new(),
            &stacks(&[("WHO", &[template("${input:who}")])]),
            &[],
            References {
                own: &no_own,
                ..references(Scope::COMMAND)
            },
        );
        assert_eq!(
            error.unwrap_err(),
            "env WHO: the template \"${input:who}\" has ${input:who}, which has no value here"
        );
    }

    #[test]
    fn templates_resolve_in_the_order_their_references_need() {
        let declared = stacks(&[
            ("A_URL", &[template("https://${env:B_HOST}/reports/")]),
            ("B_HOST", &[template("www.${env:SITE_HOST}")]),
            ("CACHE", &[template("${place:models}/cache")]),
            (
                "NLTK",
                &[template("${place:data}/nltk:${env:PLAIN}${env:EMPTY}")],
            ),
            ("PLAIN", &[value("p")]),
        ]);
        let resolved = resolve(&declared).unwrap();

        assert_eq!(
            value_of(&resolved, "A_URL"),
            "https://www.shop.example.com/reports/"
        );
        assert_eq!(value_of(&resolved, "CACHE"), "/places/models/cache");
        assert_eq!(value_of(&resolved, "NLTK"), "/places/data/nltk:p");
    }

    #[test]
    fn a_reference_to_its_own_variable_is_the_value_below_else_the_inherited_one() {
        // With nothing below, what the process inherits.

        let declared = stacks(&[("PATH", &[template("/tools/bin:${env:PATH}")])]);
        assert_eq!(
            value_of(&resolve(&declared).unwrap(), "PATH"),
            "/tools/bin:/usr/bin"
        );

        // With entries below, each in turn: text, then a template that
        // itself adds to what was there.

        let declared = stacks(&[
            (
                "LIBS",
                &[
                    value("/base"),
                    template("/app:${env:LIBS}"),
                    template("/rel:${env:LIBS}"),
                ],
            ),
            (
                "PATH",
                &[template("/a:${env:PATH}"), template("/b:${env:PATH}")],
            ),
        ]);
        let resolved = resolve(&declared).unwrap();

        assert_eq!(value_of(&resolved, "LIBS"), "/rel:/app:/base");
        assert_eq!(value_of(&resolved, "PATH"), "/b:/a:/usr/bin");

        // Another template sees the result of the entry in force.

        let declared = stacks(&[
            ("PATH", &[template("/a:${env:PATH}")]),
            ("SEEN", &[template("${env:PATH}")]),
        ]);
        assert_eq!(
            value_of(&resolve(&declared).unwrap(), "SEEN"),
            "/a:/usr/bin"
        );
    }

    #[test]
    fn an_unset_reference_a_secret_and_a_cycle_are_refused() {
        let unset = resolve(&stacks(&[("URL", &[template("https://${env:NO_HOST}/")])]));
        assert_eq!(
            unset.unwrap_err(),
            "env URL: the template \"https://${env:NO_HOST}/\" refers to ${env:NO_HOST}, which \
             is not set"
        );

        let own = resolve(&stacks(&[(
            "PYTHONPATH",
            &[template("/x:${env:PYTHONPATH}")],
        )]));
        assert!(
            own.unwrap_err()
                .contains("its own variable, which no env table below")
        );

        // A secret, as another variable and as the entry below.

        let declared = stacks(&[
            ("DB_PASSWORD", &[Declared::Secret]),
            (
                "DB_URL",
                &[template("postgres://shop:${env:DB_PASSWORD}@db/shop")],
            ),
        ]);
        let error = resolve(&declared).unwrap_err();
        assert!(error.starts_with("env DB_URL: the template "), "{error}");
        assert!(
            error.contains("${env:DB_PASSWORD}, whose value is a secret"),
            "{error}"
        );
        assert_eq!(check(Scope::ENV, &declared).unwrap_err(), error);

        let below = stacks(&[("KEY", &[Declared::Secret, template("k-${env:KEY}")])]);
        assert!(
            check(Scope::ENV, &below)
                .unwrap_err()
                .contains("whose value is a secret")
        );

        // A cycle names its chain, wherever it is entered.

        let declared = stacks(&[
            ("A", &[template("${env:B}")]),
            ("B", &[template("${env:C}")]),
            ("C", &[template("${env:A}")]),
        ]);
        assert_eq!(
            check(Scope::ENV, &declared).unwrap_err(),
            "env A: its template refers to itself through other templates: A -> B -> C -> A"
        );

        // The check passes what only a start can know.

        assert!(
            check(
                Scope::ENV,
                &stacks(&[("URL", &[template("https://${env:NO_HOST}/")])])
            )
            .is_ok()
        );
    }

    #[test]
    fn a_place_that_does_not_resolve_is_refused_with_its_reason() {
        let declared = stacks(&[("CACHE", &[template("${place:models}/cache")])]);
        let error = resolve_over(
            Vec::new(),
            &declared,
            &[],
            References {
                names: &NoNames,
                ..references(Scope::ENV)
            },
        );

        assert_eq!(
            error.unwrap_err(),
            "env CACHE: the place models has no path here"
        );
    }

    #[test]
    fn the_application_is_named_wherever_a_template_is_filled_for_one() {
        // Every scope that is filled for one application takes each of
        // the four names, in an env template and in a command line.

        for scope in [
            Scope::ENV,
            Scope::COMMAND,
            Scope::SERVICE,
            Scope::SERVER,
            Scope::VAR,
        ] {
            let template = Template::read(
                scope,
                "x",
                "${app:name}-${app:release}-${app:revision}-${app:deployment}",
            )
            .unwrap();

            assert_eq!(template.app().collect::<Vec<_>>(), App::NAMES);
        }

        let declared = stacks(&[("SERVICE", &[template("${app:name}@${app:revision}")])]);
        assert_eq!(
            value_of(&resolve(&declared).unwrap(), "SERVICE"),
            "[name]@[revision]"
        );
        assert_eq!(
            arguments(
                "run",
                &["--name=${app:deployment}".to_owned()],
                &[],
                &BTreeMap::new(),
                references(Scope::COMMAND),
            )
            .unwrap(),
            ["--name=[deployment]"]
        );
        assert_eq!(app_in("${app:release} ${env:X}"), ["release"]);

        // A name the application does not have is refused with those
        // it has, and an exec store's command, which is run for no
        // application, takes none.

        let unknown = parse("${app:host}").unwrap_err();
        assert!(
            unknown.contains(
                "has ${app:host}, which is not ${app:name}, ${app:release}, ${app:revision} or \
                 ${app:deployment}, at character 1"
            ),
            "{unknown}"
        );
        let stored = Template::read(Scope::STORE, "command: the argument", "${app:name}");
        assert!(
            stored
                .unwrap_err()
                .contains("which belongs in a template that is filled for one application,")
        );

        // Where nothing knows the application, a reference has no value.

        let app = App {
            name: "shop".to_owned(),
            release: "r3".to_owned(),
            revision: String::new(),
            deployment: "store".to_owned(),
        };
        assert_eq!(app.value("release"), Some("r3"));
        assert_eq!(app.value("revision"), Some(""));
        assert_eq!(app.value("host"), None);
        assert!(
            NoNames
                .app("X", "name")
                .unwrap_err()
                .contains("no application is known")
        );
    }

    #[test]
    fn the_key_of_the_secret_default_takes_the_applications_name_and_the_secrets() {
        let read = |text: &str| Template::read(Scope::SECRET_KEY, "[secrets.default] key", text);

        let template = read("${app:name}.${secret:name}$$").unwrap();
        assert_eq!(
            template.parts(),
            [
                Part::App("name".to_owned()),
                Part::Text(".".to_owned()),
                Part::Own(Kind::Secret, "name".to_owned()),
                Part::Text("$".to_owned()),
            ]
        );

        // What the key does not take is refused as in any template: the
        // form it had before, a mistyped reference, a stray dollar sign,
        // a reference of another kind, and what is of a release, since a
        // key is found before any release exists.

        for (text, why) in [
            (
                "${app}.${name}",
                "has ${app}, which is not ${app:name}, at character 1",
            ),
            (
                "${ap}.${secret:name}",
                "has ${ap}, which is neither ${app:name} nor ${secret:name}, at character 1",
            ),
            (
                "${app:name}.${name}",
                "has ${name}, which is neither ${app:name} nor ${secret:name}, at character 13",
            ),
            ("${secret:name} $", "has a $ that begins no reference"),
            (
                "${env:HOSTNAME}.${secret:name}",
                "has ${env:HOSTNAME}, which is neither ${app:name} nor ${secret:name},",
            ),
            (
                "${app:release}.${secret:name}",
                "has ${app:release}, which is not ${app:name},",
            ),
            (
                "${secret:app}.${secret:name}",
                "has ${secret:app}, which is not ${secret:name},",
            ),
            (
                "${store:key}",
                "has ${store:key}, which belongs in the command of an exec secret store,",
            ),
        ] {
            let error = read(text).unwrap_err();

            assert!(error.starts_with("[secrets.default] key "), "{error}");
            assert!(error.contains(why), "{error}");
        }
    }
}
