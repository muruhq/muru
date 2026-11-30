//! What a project declares by name and each way of running gives a
//! value (sections 8.7.3 and 13.8, ADRs 0096 and 0099, issues 1030 and
//! 1042): the one core under named places and named values. A name is
//! declared in the project, with a default or with none; a way of
//! running lays its own tables over the declarations; the daemon has
//! machine-wide ones under an application's; and a name's value may
//! refer to other names, so they resolve by reference, in any order,
//! with a cycle refused.
//!
//! What a value is belongs to the kind of name (`Kind`): a directory
//! with whether it is made, for a place, and a text, for a var. The rest
//! is here once: what defines a name, the order of resolution, and the
//! refusals of a name that is not declared and of one that is given a
//! value and never used.

use std::collections::{BTreeMap, BTreeSet};

/// Whether text has the form of a name: a lower-case identifier.
pub fn identifier(text: &str) -> bool {
    let mut bytes = text.bytes();

    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// A kind of name: what it is called, what declares one and gives it a
/// value, and how a value is worked out.
pub trait Kind {
    /// An entry of the project's table of declarations.
    type Declared;
    /// What one way of running gives a name, laid over the declaration.
    type Bound;
    /// A name resolved.
    type Value: Clone;

    /// What a name of the kind is called in a message: `place`.
    const NOUN: &'static str;
    /// What a way of running does to give one a value: `bound`.
    const BOUND: &'static str;
    /// What a name that nothing defines is told to do.
    const DECLARE: &'static str;

    /// Whether a declaration gives a value by itself.
    fn has_default(declared: &Self::Declared) -> bool;

    /// The names of this kind that the value in force refers to: the
    /// bound one's, else the declaration's.
    fn refers(declared: Option<&Self::Declared>, bound: Option<&Self::Bound>) -> Vec<String>;

    /// The value of `name` from what defines it, the bound one over the
    /// declaration, or why it has none. `other` gives the value of
    /// another name of the kind that this one refers to.
    fn value(
        &self,
        name: &str,
        declared: Option<&Self::Declared>,
        bound: Option<&Self::Bound>,
        other: &mut dyn FnMut(&str) -> Result<Self::Value, String>,
    ) -> Result<Self::Value, String>;
}

/// What the names of one release are resolved from.
#[derive(Debug)]
pub struct Sources<'a, D, B> {
    /// What the project declares.
    pub declared: &'a BTreeMap<String, D>,
    /// What this way of running gives, which replaces the defaults.
    pub bound: &'a BTreeMap<String, B>,
    /// The daemon's machine-wide ones: each is the release's only when
    /// a declaration, a bound one or a setting of the release reaches
    /// it. None anywhere else.
    pub shared: Option<&'a BTreeMap<String, B>>,
    /// The names the release's settings refer to, each with the setting
    /// that does, for a message: `("sendfile_roots", "reports")`.
    pub used: &'a [(String, String)],
    /// Whether a bound name that nothing declares or uses is refused, as
    /// it is where one release is all there is.
    pub refuse_unused: bool,
}

impl<D, B> Clone for Sources<'_, D, B> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D, B> Copy for Sources<'_, D, B> {}

impl<'a, D, B> Sources<'a, D, B> {
    /// Whether anything defines the name: a declaration, a bound one or
    /// a machine-wide one.
    fn defines(&self, name: &str) -> bool {
        self.declared.contains_key(name)
            || self.bound.contains_key(name)
            || self.shared.is_some_and(|shared| shared.contains_key(name))
    }

    /// Every name that is defined.
    fn names(&self) -> BTreeSet<&'a str> {
        self.declared
            .keys()
            .chain(self.bound.keys())
            .chain(self.shared.into_iter().flat_map(BTreeMap::keys))
            .map(String::as_str)
            .collect()
    }

    /// What this way of running gives the name, else the machine-wide
    /// one.
    fn bound_of(&self, name: &str) -> Option<&'a B> {
        self.bound
            .get(name)
            .or_else(|| self.shared.and_then(|shared| shared.get(name)))
    }
}

/// Resolve the names of one release: what is bound replaces the
/// defaults, then each name resolves what it refers to, in any order.
/// Refused, saying which name and why: a setting that refers to a name
/// that is not there, with the setting; whatever the kind refuses of a
/// value; a cycle, naming the chain; and, when `refuse_unused` asks, a
/// bound name that nothing declares or uses.
pub fn resolve<K: Kind>(
    kind: &K,
    sources: &Sources<'_, K::Declared, K::Bound>,
) -> Result<BTreeMap<String, K::Value>, String> {
    let mut walk = Walk {
        kind,
        sources,
        resolved: BTreeMap::new(),
        chain: Vec::new(),
    };

    // A setting that refers to a name nobody defined is said first, by
    // the setting, since that is what the reader wrote.

    for (setting, name) in sources.used {
        if !sources.defines(name) {
            return Err(format!(
                "{setting}: {}",
                undefined::<K>(name, sources.names().into_iter())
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
        walk.value(name)?;
    }

    if sources.refuse_unused {
        let used: BTreeSet<String> = sources
            .used
            .iter()
            .map(|(_, name)| name.clone())
            .chain(
                walk.resolved
                    .keys()
                    .flat_map(|name| K::refers(sources.declared.get(name), sources.bound_of(name))),
            )
            .collect();

        for name in sources.bound.keys() {
            if !sources.declared.contains_key(name) && !used.contains(name) {
                return Err(unused::<K>(
                    name,
                    sources.declared.keys().map(String::as_str),
                ));
            }
        }
    }

    Ok(walk.resolved)
}

struct Walk<'a, K: Kind> {
    kind: &'a K,
    sources: &'a Sources<'a, K::Declared, K::Bound>,
    resolved: BTreeMap<String, K::Value>,
    chain: Vec<String>,
}

impl<K: Kind> Walk<'_, K> {
    /// Resolve one name, and those it refers to first.
    fn value(&mut self, name: &str) -> Result<K::Value, String> {
        if let Some(value) = self.resolved.get(name) {
            return Ok(value.clone());
        }

        if let Some(at) = self.chain.iter().position(|link| link == name) {
            let mut chain = self.chain[at..].to_vec();
            chain.push(name.to_owned());

            return Err(format!(
                "{} {name} refers to itself: {}",
                K::NOUN,
                chain.join(" -> ")
            ));
        }

        let (kind, sources) = (self.kind, self.sources);

        if !sources.defines(name) {
            return Err(undefined::<K>(name, sources.names().into_iter()));
        }

        let value = kind.value(
            name,
            sources.declared.get(name),
            sources.bound_of(name),
            &mut |other| {
                self.chain.push(name.to_owned());
                let found = self.value(other);
                self.chain.pop();

                // A cycle is said once, by the chain, and anything else
                // by the name that refers to it.

                found.map_err(|error| {
                    if error.contains(" refers to itself: ") {
                        error
                    } else {
                        format!("{} {name}: {error}", K::NOUN)
                    }
                })
            },
        )?;

        self.resolved.insert(name.to_owned(), value.clone());
        Ok(value)
    }
}

/// What a release needs of a kind of name and has not got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// A name declared with no default, which nothing gives a value.
    Unset(String),
    /// A name a setting refers to, with the setting, which nothing
    /// declares and nothing gives a value.
    Undeclared(String, String),
}

/// The first thing a release needs that it has not got, before any
/// value is worked out: of the names it declares and those its settings
/// use, one that `given` says no table gives a value. This is what an
/// applied file's table for an application is checked against, for each
/// release the application keeps.
pub fn needed<K: Kind>(
    declared: &BTreeMap<String, K::Declared>,
    used: &[(String, String)],
    given: &dyn Fn(&str) -> bool,
) -> Option<Need> {
    let unset = declared
        .iter()
        .find(|(name, declaration)| !K::has_default(declaration) && !given(name));

    if let Some((name, _)) = unset {
        return Some(Need::Unset(name.clone()));
    }

    used.iter()
        .find(|(_, name)| !declared.contains_key(name) && !given(name))
        .map(|(setting, name)| Need::Undeclared(setting.clone(), name.clone()))
}

/// The first of an application's bound names that none of its releases
/// declares or uses, as the refusal says it, with the closest name a
/// release declares; none when every one is needed. `declared` is each
/// release's table and `used` the names their settings refer to.
pub fn first_unused<K: Kind>(
    bound: &BTreeMap<String, K::Bound>,
    declared: &[&BTreeMap<String, K::Declared>],
    used: impl Iterator<Item = String>,
) -> Option<String> {
    let names: BTreeSet<&str> = declared
        .iter()
        .flat_map(|table| table.keys().map(String::as_str))
        .collect();

    // What a declared default or a bound value refers to is used too.

    let used: BTreeSet<String> = used
        .chain(
            declared
                .iter()
                .flat_map(|table| table.values())
                .flat_map(|declaration| K::refers(Some(declaration), None)),
        )
        .chain(
            bound
                .values()
                .flat_map(|bound| K::refers(None, Some(bound))),
        )
        .collect();

    bound
        .keys()
        .find(|name| !names.contains(name.as_str()) && !used.contains(name.as_str()))
        .map(|name| unused::<K>(name, names.iter().copied()))
}

/// What a bound name that nothing declares or uses is told, with the
/// closest declared name.
pub fn unused<'a, K: Kind>(name: &str, declared: impl Iterator<Item = &'a str>) -> String {
    let hint = closest(name, declared)
        .map(|close| format!("; did you mean {close:?}?"))
        .unwrap_or_default();

    format!(
        "{} {name:?} is {} but nothing declares or uses it{hint}",
        K::NOUN,
        K::BOUND
    )
}

/// What a reference to a name that is not there is told, with the
/// closest name there is.
pub fn undefined<'a, K: Kind>(name: &str, names: impl Iterator<Item = &'a str>) -> String {
    match closest(name, names) {
        Some(close) => format!(
            "{} {name:?} is not declared; did you mean {close:?}?",
            K::NOUN
        ),
        None => format!("{} {name:?} is not declared; {}", K::NOUN, K::DECLARE),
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
