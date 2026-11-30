//! Templates in `env` tables (section 8.7.1, ADR 0097, issue 1031): a
//! value written as `{ template = "..." }` is built from places and other
//! variables when a process starts. `${place:NAME}` and
//! `${place:NAME:SUBDIR}` are a place's absolute path, `${env:NAME}` is
//! another variable of the environment the process starts with, and `$$`
//! is a dollar sign; any other `$` is refused. A value written as a
//! string is never read as a template.

use std::collections::BTreeMap;

/// One piece of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Text given as it is.
    Text(String),
    /// A place, as an `env` value's `place` names one: `NAME` or
    /// `NAME:SUBDIR`.
    Place(String),
    /// Another variable, by its name.
    Env(String),
}

/// A template, read into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    text: String,
    parts: Vec<Part>,
}

impl Template {
    /// Read the template of the variable `variable`. Refused, naming the
    /// variable, the template and where in it: a `$` that begins no
    /// reference, a reference that is not closed, one that is neither a
    /// place nor a variable, a place or a variable's name that is not
    /// one, and a secret, which a template never takes.
    pub fn parse(variable: &str, text: &str) -> Result<Self, String> {
        let refused = |at: usize, why: String| {
            format!(
                "env {variable}: the template {text:?} {why} at character {}",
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

            let part = match reference.split_once(':') {
                Some(("place", place)) => {
                    crate::check_env_place(variable, place).map_err(|error| {
                        let error = error
                            .strip_prefix(&format!("env {variable}: "))
                            .unwrap_or(&error);

                        refused(
                            at,
                            format!("names no place with ${{{reference}}} ({error})"),
                        )
                    })?;

                    Part::Place(place.to_owned())
                }
                Some(("env", name)) if crate::valid_env_name(name) => Part::Env(name.to_owned()),
                Some(("env", name)) => {
                    return Err(refused(
                        at,
                        format!("refers to {name:?}, which is not a variable name,"),
                    ));
                }
                Some(("secret", _)) => {
                    return Err(refused(
                        at,
                        format!(
                            "refers to a secret with ${{{reference}}}, which a template never \
                             takes (give the whole value as one secret)"
                        ),
                    ));
                }
                _ => {
                    return Err(refused(
                        at,
                        format!(
                            "has ${{{reference}}}, which is neither ${{place:NAME}} nor \
                             ${{env:NAME}},"
                        ),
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

    /// The places it names, each as written: `NAME` or `NAME:SUBDIR`.
    pub fn places(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Place(place) => Some(place.as_str()),
            _ => None,
        })
    }

    /// The pieces of text between its references, which in a service's
    /// table may hold the service's placeholders.
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
    }

    /// Whether it refers to the variable `variable`.
    pub fn refers_to(&self, variable: &str) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Part::Env(name) if name == variable))
    }
}

/// Whether the template `text` of `variable` refers to the variable
/// itself; a text that is no template refers to nothing.
pub fn refers_to_itself(variable: &str, text: &str) -> bool {
    Template::parse(variable, text).is_ok_and(|template| template.refers_to(variable))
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
    /// The absolute path of a place, given the variable and the
    /// reference, `NAME:` or `NAME:SUBDIR`.
    pub place: &'a dyn Fn(&str, &str) -> Result<String, String>,
    /// What a piece of the text written between a template's references
    /// stands for, given the variable and the piece: itself (`as_written`)
    /// wherever a table has no placeholders of its own, and the piece
    /// with a command's inputs in place in a command's table (issue
    /// 1034). What a reference brings in is never given to it.
    pub written: &'a dyn Fn(&str, &str) -> Result<String, String>,
}

/// A piece of a template's text as it was written: what `Resolver` is
/// given as `written` where a table has no placeholders to fill.
pub fn as_written(_variable: &str, text: &str) -> Result<String, String> {
    Ok(text.to_owned())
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
            Declared::Place(place) => return (self.place)(name, place),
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

        let template = Template::parse(name, text)?;
        chain.push((name.to_owned(), level));
        let mut value = String::new();

        for part in template.parts() {
            match part {
                Part::Text(text) => value.push_str(&(self.written)(name, text)?),
                Part::Place(place) => {
                    let reference = crate::places::env_place_reference(place);
                    value.push_str(&(self.place)(name, &reference)?);
                }
                Part::Env(other) => {
                    value.push_str(&self.referred(name, level, other, text, chain)?)
                }
            }
        }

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
        let secret = || {
            refused(
                "whose value is a secret; a template takes no secret, so give the whole value \
                 as one secret",
            )
        };

        // Its own variable: the entry below this one, else what the
        // process inherits.

        if other == name {
            if level == 0 {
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
            Some(Declared::Value(_) | Declared::Place(_)) | None => {
                (self.other)(other).ok_or_else(|| refused("which is not set"))
            }
        }
    }
}

/// Check what can be known of an environment's templates before any
/// value is: the form of each template in force and of those it refers
/// to, that none refers to a secret and that none is in a cycle. A
/// reference to a variable that is not set is found when the environment
/// is built, by `Resolver`.
pub fn check(declared: &BTreeMap<String, Vec<Declared>>) -> Result<(), String> {
    Resolver {
        declared,
        other: &|_| Some(String::new()),
        inherited: &|_| Some(String::new()),
        place: &|_, _| Ok(String::new()),
        written: &as_written,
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
    values: Vec<(String, String)>,
    declared: &BTreeMap<String, Vec<Declared>>,
    base: &[(String, String)],
    place: &dyn Fn(&str, &str) -> Result<String, String>,
) -> Result<Vec<(String, String)>, String> {
    resolve_over_written(values, declared, base, place, &as_written)
}

/// As `resolve_over`, with `written` giving what each piece of text
/// between a template's references stands for: a command's inputs are
/// filled there (issue 1034), after the template is read, so that an
/// input's value is never read as a reference, and never in what a
/// reference brings in.
pub fn resolve_over_written(
    mut values: Vec<(String, String)>,
    declared: &BTreeMap<String, Vec<Declared>>,
    base: &[(String, String)],
    place: &dyn Fn(&str, &str) -> Result<String, String>,
    written: &dyn Fn(&str, &str) -> Result<String, String>,
) -> Result<Vec<(String, String)>, String> {
    let resolved = Resolver {
        declared,
        other: &|name| lookup(&values, name).or_else(|| lookup(base, name)),
        inherited: &|name| lookup(base, name),
        place,
        written,
    }
    .resolve()?;

    values.extend(resolved);
    Ok(values)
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

        resolve_over(values, declared, &base, &|_, place| {
            Ok(format!("/places/{}", place.replace(':', "/")))
        })
    }

    fn value_of(resolved: &[(String, String)], name: &str) -> String {
        lookup(resolved, name).unwrap()
    }

    #[test]
    fn a_template_is_read_into_text_places_and_variables() {
        let template =
            Template::parse("X", "${place:models}/a$$b:${place:data:hf}:${env:PATH}").unwrap();

        assert_eq!(
            template.parts(),
            [
                Part::Place("models".to_owned()),
                Part::Text("/a$b:".to_owned()),
                Part::Place("data:hf".to_owned()),
                Part::Text(":".to_owned()),
                Part::Env("PATH".to_owned()),
            ]
        );
        assert_eq!(template.places().collect::<Vec<_>>(), ["models", "data:hf"]);
        assert!(template.refers_to("PATH"));
        assert!(!template.refers_to("X"));
        assert!(refers_to_itself("PATH", "/opt/bin:${env:PATH}"));
        assert!(!refers_to_itself("PATH", "/opt/bin:$PATH"));
        assert_eq!(Template::parse("X", "").unwrap().parts(), []);
    }

    #[test]
    fn a_dollar_that_begins_no_reference_is_refused_with_where_it_is() {
        for (text, why, at) in [
            ("a$HOME", "begins no reference", 2),
            ("cost: 5$", "begins no reference", 8),
            ("${env:HOME", "is not closed", 1),
            ("x${HOME}", "neither ${place:NAME} nor ${env:NAME}", 2),
            ("${file:/etc/x}", "neither ${place:NAME} nor ${env:NAME}", 1),
            ("${env:2X}", "not a variable name", 1),
            ("${env:}", "not a variable name", 1),
            ("${place:Bad Name}", "names no place", 1),
            ("é${secret:vault:key}", "which a template never takes", 2),
        ] {
            let error = Template::parse("X", text).unwrap_err();

            assert!(error.starts_with("env X: the template "), "{error}");
            assert!(error.contains(why), "{error}");
            assert!(error.ends_with(&format!("at character {at}")), "{error}");
        }
    }

    #[test]
    fn templates_resolve_in_the_order_their_references_need() {
        let declared = stacks(&[
            ("A_URL", &[template("https://${env:B_HOST}/reports/")]),
            ("B_HOST", &[template("www.${env:SITE_HOST}")]),
            ("CACHE", &[template("${place:models}/cache")]),
            (
                "NLTK",
                &[template("${place:data:nltk}:${env:PLAIN}${env:EMPTY}")],
            ),
            ("PLAIN", &[value("p")]),
        ]);
        let resolved = resolve(&declared).unwrap();

        assert_eq!(
            value_of(&resolved, "A_URL"),
            "https://www.shop.example.com/reports/"
        );
        assert_eq!(value_of(&resolved, "CACHE"), "/places/models//cache");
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
        assert_eq!(check(&declared).unwrap_err(), error);

        let below = stacks(&[("KEY", &[Declared::Secret, template("k-${env:KEY}")])]);
        assert!(
            check(&below)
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
            check(&declared).unwrap_err(),
            "env A: its template refers to itself through other templates: A -> B -> C -> A"
        );

        // The check passes what only a start can know.

        assert!(check(&stacks(&[("URL", &[template("https://${env:NO_HOST}/")])])).is_ok());
    }

    #[test]
    fn a_place_that_does_not_resolve_is_refused_with_its_reason() {
        let declared = stacks(&[("CACHE", &[template("${place:models}/cache")])]);
        let error = resolve_over(Vec::new(), &declared, &[], &|variable, place| {
            Err(format!("env {variable}: the place {place} is not bound"))
        });

        assert_eq!(
            error.unwrap_err(),
            "env CACHE: the place models: is not bound"
        );
    }
}
