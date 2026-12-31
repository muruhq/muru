//! Request filters (section 11.2 of the specification, ADR 0148): a
//! filter has a name and says which requests it matches, and whatever
//! chooses requests, the access log or a reader of the finished ones,
//! takes lists of them.
//!
//! The controller checks lists and warns of names nothing defines, and
//! the edge tries the filters on each request. Both resolve a name here,
//! so they cannot disagree about what it means.
//!
//! Filters are defined at three levels, as client classes are (ADR
//! 0123): the operator's, an application's for the way it is run, and
//! its project's. The outermost definition of a name is the one in
//! force, and where a list or a filter is written says which levels it
//! may name.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::durations::{format_duration, parse_duration};
use crate::patterns::Pattern;

/// The most entries a list of the stream of finished requests takes.
pub const MAX_ENTRIES: usize = 16;

/// The names of the filters Muru defines, as they are listed.
pub const BUILTIN: [&str; 4] = ["errors", "http-errors", "websocket-errors", "slow"];

/// The outcomes of a WebSocket's close that `websocket_close` takes.
pub const CLOSES: [&str; 9] = [
    "normal",
    "going_away",
    "idle_timeout",
    "drained",
    "abnormal",
    "too_large",
    "protocol_error",
    "server_error",
    "other",
];

/// Whether a filter may have a name: lowercase letters, digits and
/// hyphens, up to 63 characters.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether a filter may be defined with a name: a name, and none that
/// Muru defines or that an entry reads as something else.
pub fn check_name(name: &str) -> Result<(), String> {
    if !is_name(name) {
        return Err(format!(
            "{name:?} is not a valid request filter name: lowercase letters, digits and \
             hyphens, up to 63 characters"
        ));
    }

    if BUILTIN.contains(&name) || ["all", "none", "path"].contains(&name) {
        return Err(format!(
            "{name} is a name Muru gives a meaning of its own; give the filter another name"
        ));
    }

    Ok(())
}

/// What one entry of a list asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asks {
    /// Every request: `all`.
    All,
    /// No request: `none`.
    None,
    /// The requests the filter of this name matches.
    Named(String),
    /// The filter `slow`, with this time in place of its own.
    Slow(Duration),
    /// The filter `http-errors`, narrowed to these statuses: a class, as
    /// in `http-errors:5xx`, or one, as in `http-errors:404`.
    HttpErrors(RangeInclusive<u16>),
    /// The requests whose path the pattern covers.
    Path(Pattern),
}

/// One entry of a list, with the text it was written as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The entry as it was written.
    pub text: String,
    /// What it asks for.
    pub asks: Asks,
}

impl Entry {
    /// Read an entry: `all`, `none`, a filter's name, `slow:DURATION`,
    /// `http-errors:STATUS` or `path:PATTERN`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let asks = match text.split_once(':') {
            Some(("slow", value)) => {
                Asks::Slow(parse_duration(value).map_err(|error| format!("{text}: {error}"))?)
            }
            Some(("http-errors", value)) => {
                let statuses = parse_status(value)
                    .ok()
                    .filter(|statuses| !value.contains('-') && *statuses.start() >= 400)
                    .ok_or_else(|| {
                        format!(
                            "{text:?}: http-errors takes 4xx, 5xx or one status from 400 to 599; \
                             for any other, define a request filter with a status key and name it"
                        )
                    })?;
                Asks::HttpErrors(statuses)
            }
            Some(("path", value)) => {
                crate::paths::check_text(value)?;
                Asks::Path(
                    Pattern::parse(&crate::paths::of_text(value))
                        .map_err(|error| format!("{text}: {error}"))?,
                )
            }
            Some((name, _)) => {
                return Err(format!(
                    "{text:?}: {name:?} takes no value; only slow:DURATION, \
                     http-errors:STATUS and path:PATTERN do"
                ));
            }
            None => match text {
                "all" => Asks::All,
                "none" => Asks::None,
                "path" => {
                    return Err("path needs a pattern, as in path:/api".to_owned());
                }
                name if is_name(name) => Asks::Named(name.to_owned()),
                other if other.starts_with('/') => {
                    return Err(format!(
                        "{other:?} is not a request filter's name; a path is written path:{other}"
                    ));
                }
                other => {
                    return Err(format!(
                        "{other:?} is not a request filter's name, slow:DURATION, \
                         http-errors:STATUS or path:PATTERN"
                    ));
                }
            },
        };

        Ok(Self {
            text: text.to_owned(),
            asks,
        })
    }
}

/// What a list is for, which says whether `all` and `none` may be in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The requests to take, its entries alternatives.
    Include,
    /// Any other list: of what to leave out, of what must all hold, or
    /// of what to mark.
    Other,
}

/// Read a list: its entries, with `all` and `none` alone and in a list
/// of what to take.
pub fn parse_list(texts: &[String], kind: Kind) -> Result<Vec<Entry>, String> {
    let entries: Vec<Entry> = texts
        .iter()
        .map(|text| Entry::parse(text))
        .collect::<Result<_, _>>()?;

    if let Some(whole) = entries
        .iter()
        .find(|entry| matches!(entry.asks, Asks::All | Asks::None))
    {
        if kind != Kind::Include {
            return Err(format!(
                "{} has no place here; it goes alone in a list of the requests to take",
                whole.text
            ));
        }

        if entries.len() > 1 {
            return Err(format!("{} goes alone in a list", whole.text));
        }
    }

    Ok(entries)
}

/// Where a filter is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// The operator's, for every application: the node's.
    Operator,
    /// One application's, for the way it is run.
    Application,
    /// The project's.
    Project,
    /// Muru's own.
    Builtin,
}

impl Level {
    /// What a filter of this level may name.
    pub fn reach(self) -> Reach {
        match self {
            Level::Operator => Reach::Operator,
            Level::Application => Reach::Every,
            Level::Project | Level::Builtin => Reach::Project,
        }
    }
}

/// What the names in a list or a filter may mean, from where it is
/// written. Muru's own filters are open to every one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// The operator's filters alone: what is written for the node.
    Operator,
    /// Those of every level: what is written for one application by
    /// whoever runs it.
    Every,
    /// The project's alone: what a project writes. A name of its own
    /// that a level above it replaces means the replacement.
    Project,
}

impl Reach {
    fn sees(self, level: Level) -> bool {
        match self {
            Self::Operator => level == Level::Operator,
            Self::Every => true,
            Self::Project => level == Level::Project,
        }
    }
}

/// Which of a request's paths a pattern is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathOf {
    /// The path the client sent.
    Client,
    /// The path the application's release sees, which its own rules are
    /// compared with.
    Application,
}

/// An entry of a list with where the list is written, which says what a
/// name in it may mean and which path a pattern in it is compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The entry.
    pub entry: Entry,
    /// What it may name.
    pub reach: Reach,
    /// The path a `path:` entry is compared with.
    pub path_of: PathOf,
}

impl Listed {
    /// The entries of one list, all written in one place.
    pub fn all(entries: Vec<Entry>, reach: Reach, path_of: PathOf) -> Vec<Self> {
        entries
            .into_iter()
            .map(|entry| Self {
                entry,
                reach,
                path_of,
            })
            .collect()
    }

    /// The entries as they were written.
    pub fn texts(list: &[Self]) -> Vec<String> {
        list.iter()
            .map(|listed| listed.entry.text.clone())
            .collect()
    }
}

/// A filter, as it is defined. Every key given has to hold, and a key
/// with several entries holds when any of them does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Its name.
    pub name: String,
    /// The path patterns, any of which covers the path.
    pub paths: Vec<Pattern>,
    /// The patterns cover the paths themselves and nothing under them.
    pub exact: bool,
    /// The methods, upper case.
    pub methods: Vec<String>,
    /// The hosts, lower case, by the name the request carried or the
    /// virtual host's own.
    pub hosts: Vec<String>,
    /// The client classes.
    pub client_classes: Vec<String>,
    /// The applications; none in an application's own filter.
    pub apps: Vec<String>,
    /// The virtual hosts, by their configured names.
    pub virtual_hosts: Vec<String>,
    /// The worker groups.
    pub groups: Vec<String>,
    /// The response statuses.
    pub status: Vec<RangeInclusive<u16>>,
    /// The least total time.
    pub slower_than: Option<Duration>,
    /// Muru's reasons for a response.
    pub reasons: Vec<String>,
    /// The outcomes of a WebSocket's close.
    pub websocket_close: Vec<String>,
    /// Filters of which one has to match.
    pub any_of: Vec<Entry>,
    /// Filters that all have to match.
    pub all_of: Vec<Entry>,
    /// Filters none of which may match.
    pub none_of: Vec<Entry>,
}

impl Filter {
    /// The filter's keys as they are written: `status = ['4xx', '5xx']`.
    pub fn describe(&self) -> String {
        self.keys().join(", ")
    }

    /// The filter as a TOML document of its own.
    pub fn to_toml(&self) -> String {
        format!("name = '{}'\n{}\n", self.name, self.keys().join("\n"))
    }

    /// Each key with its value as TOML. A key that takes only a list is
    /// one, whatever it holds.
    fn keys(&self) -> Vec<String> {
        let quote = |value: &String| {
            if value.contains('\'') {
                format!("{value:?}")
            } else {
                format!("'{value}'")
            }
        };

        let key = |name: &str, values: Vec<String>| {
            let quoted: Vec<String> = values.iter().map(quote).collect();

            match quoted.as_slice() {
                [] => None,
                [one] if name != "paths" && !name.starts_with("match.") => {
                    Some(format!("{name} = {one}"))
                }
                _ => Some(format!("{name} = [{}]", quoted.join(", "))),
            }
        };

        let texts = |entries: &[Entry]| -> Vec<String> {
            entries.iter().map(|entry| entry.text.clone()).collect()
        };

        let time = self.slower_than.map(format_duration);

        let keys = [
            key("paths", self.paths.iter().map(Pattern::text).collect()),
            self.exact.then(|| "exact = true".to_owned()),
            key("match.client_class", self.client_classes.clone()),
            key("match.host", self.hosts.clone()),
            key("match.method", self.methods.clone()),
            key("app", self.apps.clone()),
            key("virtual_host", self.virtual_hosts.clone()),
            key("group", self.groups.clone()),
            key("status", self.status.iter().map(status_text).collect()),
            key("slower_than", time.into_iter().collect()),
            key("reason", self.reasons.clone()),
            key("websocket_close", self.websocket_close.clone()),
            key("any_of", texts(&self.any_of)),
            key("all_of", texts(&self.all_of)),
            key("none_of", texts(&self.none_of)),
        ];

        keys.into_iter().flatten().collect()
    }
}

/// A status of a filter as it is written.
fn status_text(range: &RangeInclusive<u16>) -> String {
    let (first, last) = (*range.start(), *range.end());

    if first == last {
        first.to_string()
    } else if first.is_multiple_of(100) && last == first + 99 {
        format!("{}xx", first / 100)
    } else {
        format!("{first}-{last}")
    }
}

/// Read a status of a filter: `404`, `500-503` or `4xx`.
pub fn parse_status(text: &str) -> Result<RangeInclusive<u16>, String> {
    let wrong = || format!("{text:?} is not a status such as 404, 500-503 or 4xx");

    let number = |text: &str| {
        text.parse::<u16>()
            .ok()
            .filter(|status| text.len() == 3 && (100..600).contains(status))
            .ok_or_else(wrong)
    };

    if let Some(class) = text.strip_suffix("xx") {
        return match class {
            "1" | "2" | "3" | "4" | "5" => {
                let class = class.parse::<u16>().map_err(|_| wrong())?;
                Ok(class * 100..=class * 100 + 99)
            }
            _ => Err(wrong()),
        };
    }

    match text.split_once('-') {
        Some((first, last)) => {
            let (first, last) = (number(first)?, number(last)?);

            if first > last {
                return Err(wrong());
            }

            Ok(first..=last)
        }
        None => number(text).map(|status| status..=status),
    }
}

/// The filters Muru defines. `access_log = ['errors', 'slow']` is every
/// response with a 4xx or 5xx status but 404 and 499, the status of a
/// request whose client left before its response, every WebSocket that ended
/// other than in order, and every request of a second or more.
fn builtin() -> Vec<Filter> {
    let named = |name: &str| Entry {
        text: name.to_owned(),
        asks: Asks::Named(name.to_owned()),
    };

    vec![
        Filter {
            name: "http-errors".to_owned(),
            status: vec![400..=499, 500..=599],
            ..Filter::default()
        },
        Filter {
            name: "websocket-errors".to_owned(),
            websocket_close: CLOSES
                .iter()
                .filter(|close| !matches!(**close, "normal" | "going_away"))
                .map(|&close| close.to_owned())
                .collect(),
            ..Filter::default()
        },
        Filter {
            name: "errors".to_owned(),
            any_of: vec![named("http-errors"), named("websocket-errors")],
            none_of: vec![
                Entry {
                    text: "http-errors:404".to_owned(),
                    asks: Asks::HttpErrors(404..=404),
                },
                Entry {
                    text: "http-errors:499".to_owned(),
                    asks: Asks::HttpErrors(499..=499),
                },
            ],
            ..Filter::default()
        },
        Filter {
            name: "slow".to_owned(),
            slower_than: Some(SLOW),
            ..Filter::default()
        },
    ]
}

/// What `slow` with no time of its own takes a request as slow from.
pub const SLOW: Duration = Duration::from_secs(1);

/// What a filter reads of a request. What is not known of one that has
/// not finished is none, and a filter that asks for it does not match.
#[derive(Debug, Clone, Copy, Default)]
pub struct Facts<'a> {
    /// The path the client sent, in its canonical spelling, without the
    /// query string.
    pub client_path: &'a str,
    /// The path the release sees, spelled alike; the client's for a
    /// request no application took.
    pub app_path: &'a str,
    /// The method.
    pub method: &'a str,
    /// The names a host list may give the request by: the one it
    /// carried, its virtual host's, and that of the declared host an
    /// automatic one is like.
    pub hosts: [Option<&'a str>; 3],
    /// The virtual host's configured name.
    pub virtual_host: &'a str,
    /// The class the request ended with.
    pub client_class: &'a str,
    /// The application.
    pub app: &'a str,
    /// The worker group.
    pub group: &'a str,
    /// The response's status.
    pub status: Option<u16>,
    /// Muru's reason for the response.
    pub reason: Option<&'a str>,
    /// The total time, or for a request in flight its age so far; none
    /// for the record of a WebSocket closing, whose time is how long it
    /// was open.
    pub total: Option<Duration>,
    /// How a WebSocket closed, on the record of it closing.
    pub websocket_close: Option<&'a str>,
}

impl Facts<'_> {
    fn path(&self, of: PathOf) -> &str {
        match of {
            PathOf::Client => self.client_path,
            PathOf::Application => self.app_path,
        }
    }
}

/// An entry of a list with its name resolved.
#[derive(Debug, Clone)]
enum Item {
    /// The same for every request: `all`, `none` or a name that nothing
    /// defines, which matches no request.
    Always(bool),
    /// The filter at this place in its set.
    Filter(usize),
    Slow(Duration),
    Status(RangeInclusive<u16>),
    Path(Pattern, PathOf),
}

/// A filter in force, compiled.
#[derive(Debug, Clone)]
struct Compiled {
    filter: Filter,
    level: Level,
    path_of: PathOf,
    any_of: Vec<Item>,
    all_of: Vec<Item>,
    none_of: Vec<Item>,
    /// The filter is one of a circle of names, so it matches nothing.
    circular: bool,
    /// The names it, or a filter it names, asks for that are not there.
    missing: BTreeSet<String>,
}

/// The filters one application's requests are tried against, or the
/// node's: of each name the definition of the outermost level.
#[derive(Debug, Clone)]
pub struct Set {
    filters: Vec<Compiled>,
    places: BTreeMap<String, usize>,
    /// Each name with the levels that define it.
    levels: BTreeMap<String, BTreeSet<Level>>,
}

impl Default for Set {
    fn default() -> Self {
        Self::new(&[])
    }
}

/// An entry of a list that names something nothing defines, itself or
/// through the filter it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The entry, as it was written.
    pub entry: String,
    /// The names that are not there: the entry's own, or those its
    /// filter comes to ask for.
    pub names: Vec<String>,
}

impl Missing {
    /// What is wrong, to follow what the list is called: `names the
    /// request filter bots, which is not defined, so it matches no
    /// request`, or for a list judged for one release, `of`, `which
    /// shop@r6 does not define, so it matches no request of shop@r6`.
    pub fn describe(&self, of: Option<&str>) -> String {
        let names = self.names.join(" and ");

        let match_ = if self.names.len() == 1 {
            "matches"
        } else {
            "match"
        };

        let (undefined, request) = match of {
            Some(of) => (
                format!("which {of} does not define"),
                format!("no request of {of}"),
            ),
            None if self.names.len() == 1 => {
                ("which is not defined".to_owned(), "no request".to_owned())
            }
            None => ("which are not defined".to_owned(), "no request".to_owned()),
        };

        if self.names == [self.entry.as_str()] {
            format!("names the request filter {names}, {undefined}, so it matches {request}")
        } else {
            format!(
                "names the request filter {}, which asks for {names}, {undefined}, so {names} \
                 {match_} {request}",
                self.entry
            )
        }
    }
}

/// A list with its names resolved in one [`Set`].
#[derive(Debug, Clone, Default)]
pub struct List {
    items: Vec<Item>,
    /// The entries that name something nothing defines.
    pub missing: Vec<Missing>,
}

impl Set {
    /// The filters in force of those `levels` define, with Muru's own.
    pub fn new(levels: &[(Level, &[Filter])]) -> Self {
        let own = builtin();
        let mut ordered: Vec<(Level, &[Filter])> = levels.to_vec();
        ordered.push((Level::Builtin, &own));
        ordered.sort_by_key(|(level, _)| *level);

        let mut filters: Vec<Compiled> = Vec::new();
        let mut places: BTreeMap<String, usize> = BTreeMap::new();
        let mut defined: BTreeMap<String, BTreeSet<Level>> = BTreeMap::new();

        for (level, declared) in ordered {
            for filter in declared {
                defined
                    .entry(filter.name.clone())
                    .or_default()
                    .insert(level);

                if places.contains_key(&filter.name) {
                    continue;
                }

                // A filter for every application compares the client's
                // path, one for its application that application's.

                let path_of = match level {
                    Level::Operator if filter.apps.is_empty() => PathOf::Client,
                    _ => PathOf::Application,
                };

                places.insert(filter.name.clone(), filters.len());
                filters.push(Compiled {
                    filter: filter.clone(),
                    level,
                    path_of,
                    any_of: Vec::new(),
                    all_of: Vec::new(),
                    none_of: Vec::new(),
                    circular: false,
                    missing: BTreeSet::new(),
                });
            }
        }

        let mut set = Self {
            filters,
            places,
            levels: defined,
        };
        set.link();
        set
    }

    /// Resolve the names filters give each other, find the circles among
    /// them, and carry what is missing up to the filters that name it.
    fn link(&mut self) {
        let mut named: Vec<Vec<usize>> = Vec::with_capacity(self.filters.len());

        for place in 0..self.filters.len() {
            let compiled = &self.filters[place];
            let reach = compiled.level.reach();
            let path_of = compiled.path_of;
            let mut missing = BTreeSet::new();
            let mut names = Vec::new();

            let mut items = |entries: &[Entry]| -> Vec<Item> {
                entries
                    .iter()
                    .map(|entry| {
                        let item = self.item(entry, reach, path_of);

                        match (&item, &entry.asks) {
                            (Item::Filter(place), _) => names.push(*place),
                            (Item::Always(false), Asks::Named(name)) => {
                                missing.insert(name.clone());
                            }
                            _ => {}
                        }

                        item
                    })
                    .collect()
            };

            let any_of = items(&compiled.filter.any_of);
            let all_of = items(&compiled.filter.all_of);
            let none_of = items(&compiled.filter.none_of);
            let compiled = &mut self.filters[place];
            compiled.any_of = any_of;
            compiled.all_of = all_of;
            compiled.none_of = none_of;
            compiled.missing = missing;
            named.push(names);
        }

        // What each filter comes to name, itself among it when it is in a
        // circle.

        for place in 0..named.len() {
            let mut reached = BTreeSet::new();
            let mut waiting = named[place].clone();

            while let Some(next) = waiting.pop() {
                if reached.insert(next) {
                    waiting.extend(&named[next]);
                }
            }

            self.filters[place].circular = reached.contains(&place);

            let missing: Vec<String> = reached
                .iter()
                .flat_map(|&next| self.filters[next].missing.iter().cloned())
                .collect();
            self.filters[place].missing.extend(missing);
        }
    }

    /// An entry with its name resolved for what is written with `reach`.
    fn item(&self, entry: &Entry, reach: Reach, path_of: PathOf) -> Item {
        match &entry.asks {
            Asks::All => Item::Always(true),
            Asks::None => Item::Always(false),
            Asks::Slow(time) => Item::Slow(*time),
            Asks::HttpErrors(statuses) => Item::Status(statuses.clone()),
            Asks::Path(pattern) => Item::Path(pattern.clone(), path_of),
            Asks::Named(name) => self
                .place(name, reach)
                .map_or(Item::Always(false), Item::Filter),
        }
    }

    /// Where the filter `name` is, when what is written with `reach` may
    /// name it.
    fn place(&self, name: &str, reach: Reach) -> Option<usize> {
        self.levels
            .get(name)?
            .iter()
            .any(|&level| level == Level::Builtin || reach.sees(level))
            .then(|| self.places.get(name).copied())
            .flatten()
    }

    /// Resolve a list.
    pub fn list(&self, entries: &[Listed]) -> List {
        let mut list = List::default();

        for Listed {
            entry,
            reach,
            path_of,
        } in entries
        {
            let item = self.item(entry, *reach, *path_of);

            let names: Vec<String> = match (&item, &entry.asks) {
                (Item::Filter(place), _) => self.filters[*place].missing.iter().cloned().collect(),
                (Item::Always(false), Asks::Named(name)) => vec![name.clone()],
                _ => Vec::new(),
            };

            if !names.is_empty() {
                list.missing.push(Missing {
                    entry: entry.text.clone(),
                    names,
                });
            }

            list.items.push(item);
        }

        list
    }

    /// The names a list written with `reach` can find, Muru's first.
    pub fn names(&self, reach: Reach) -> Vec<&str> {
        let own = self
            .levels
            .iter()
            .filter(|(name, levels)| {
                !BUILTIN.contains(&name.as_str()) && levels.iter().any(|&level| reach.sees(level))
            })
            .map(|(name, _)| name.as_str());

        BUILTIN.into_iter().chain(own).collect()
    }

    /// The filters in force, those of the outermost level first and
    /// Muru's own last.
    pub fn filters(&self) -> impl Iterator<Item = InSet<'_>> {
        self.filters.iter().map(|compiled| InSet {
            filter: &compiled.filter,
            level: compiled.level,
            path_of: compiled.path_of,
            circular: compiled.circular,
        })
    }

    /// Whether a filter in force asks for the host of a request.
    pub fn asks_hosts(&self) -> bool {
        self.filters
            .iter()
            .any(|compiled| !compiled.filter.hosts.is_empty())
    }

    /// The names the filters in force give each other that nothing
    /// defines, each with the filter that has it.
    pub fn missing(&self) -> Vec<(&str, Missing)> {
        let mut missing = Vec::new();

        for compiled in &self.filters {
            let filter = &compiled.filter;
            let lists = [
                (&filter.any_of, &compiled.any_of),
                (&filter.all_of, &compiled.all_of),
                (&filter.none_of, &compiled.none_of),
            ];

            for (entry, item) in lists
                .into_iter()
                .flat_map(|(entries, items)| entries.iter().zip(items))
            {
                if let (Item::Always(false), Asks::Named(name)) = (item, &entry.asks) {
                    missing.push((
                        filter.name.as_str(),
                        Missing {
                            entry: entry.text.clone(),
                            names: vec![name.clone()],
                        },
                    ));
                }
            }
        }

        missing
    }

    /// The filters in a circle of names, which match nothing.
    pub fn circular(&self) -> Vec<&str> {
        self.filters
            .iter()
            .filter(|compiled| compiled.circular)
            .map(|compiled| compiled.filter.name.as_str())
            .collect()
    }
}

/// A filter in force in a [`Set`].
#[derive(Debug, Clone, Copy)]
pub struct InSet<'a> {
    /// The filter, as it is defined.
    pub filter: &'a Filter,
    /// The level that defines it.
    pub level: Level,
    /// The path its patterns are compared with.
    pub path_of: PathOf,
    /// It is one of a circle of names, so it matches nothing.
    pub circular: bool,
}

/// Every filter defined on a node, by where it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Levels {
    /// The operator's, for every application.
    pub node: Vec<Filter>,
    /// By application, each of its releases that is served with the
    /// filters that are its own.
    pub apps: BTreeMap<String, BTreeMap<String, Own>>,
}

/// The filters of one release of an application.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Own {
    /// The application's, for the way it is run.
    pub application: Vec<Filter>,
    /// The project's.
    pub project: Vec<Filter>,
}

/// The filters in force on a node: the node's own, and for a release
/// whose application or project defines filters, the set of its requests.
#[derive(Debug, Clone, Default)]
pub struct Defined {
    node: Arc<Set>,
    /// By application, each of its releases that is served with its set,
    /// the node's own when it defines none.
    apps: BTreeMap<String, BTreeMap<String, Arc<Set>>>,
}

impl Defined {
    /// The filters in force of those `levels` have, with Muru's.
    pub fn new(levels: &Levels) -> Self {
        let node = Arc::new(Set::new(&[(Level::Operator, &levels.node)]));

        let set = |own: &Own| {
            if own.application.is_empty() && own.project.is_empty() {
                return Arc::clone(&node);
            }

            Arc::new(Set::new(&[
                (Level::Operator, &levels.node),
                (Level::Application, &own.application),
                (Level::Project, &own.project),
            ]))
        };

        let apps = levels
            .apps
            .iter()
            .map(|(app, releases)| {
                let releases = releases
                    .iter()
                    .map(|(release, own)| (release.clone(), set(own)))
                    .collect();
                (app.clone(), releases)
            })
            .collect();

        Self { node, apps }
    }

    /// The node's set, for what is tied to no application.
    pub fn of_node(&self) -> &Arc<Set> {
        &self.node
    }

    /// The set a release's requests are tried against.
    pub fn of(&self, app: &str, release: &str) -> &Arc<Set> {
        self.apps
            .get(app)
            .and_then(|releases| releases.get(release))
            .unwrap_or(&self.node)
    }

    /// The releases of `app` that are served, each with its set.
    pub fn releases(&self, app: &str) -> impl Iterator<Item = (&str, &Arc<Set>)> {
        self.apps
            .get(app)
            .into_iter()
            .flatten()
            .map(|(release, set)| (release.as_str(), set))
    }

    /// Each release that is served with its application and its set.
    pub fn every(&self) -> impl Iterator<Item = (&str, &str, &Arc<Set>)> {
        self.apps.iter().flat_map(|(app, releases)| {
            releases
                .iter()
                .map(|(release, set)| (app.as_str(), release.as_str(), set))
        })
    }

    /// Whether a filter in force anywhere asks for the host of a request.
    pub fn asks_hosts(&self) -> bool {
        self.node.asks_hosts() || self.every().any(|(_, _, set)| set.asks_hosts())
    }
}

/// What has been found of one request: which of the first 64 filters of
/// its set have been tried, and which of those matched. Whoever tries
/// the request next begins with it.
#[derive(Debug, Default)]
pub struct Answers {
    known: AtomicU64,
    matched: AtomicU64,
}

impl Answers {
    /// Take what `tried` found.
    pub fn learn(&self, tried: &Tried<'_>) {
        // The matches go in before the filters are said to be tried, and
        // are read after, so that whoever sees one tried sees how it did.

        self.matched.fetch_or(tried.matched, Ordering::Release);
        self.known.fetch_or(tried.known, Ordering::Release);
    }
}

impl List {
    /// Whether the list has no entry.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Whether one entry at least matches.
    pub fn any(&self, tried: &mut Tried<'_>) -> bool {
        self.items.iter().any(|item| tried.item(item))
    }

    /// Which entries match, the first as the lowest bit. A list longer
    /// than 64 is not one this is asked of.
    pub fn matching(&self, tried: &mut Tried<'_>) -> u64 {
        self.items
            .iter()
            .take(64)
            .enumerate()
            .filter(|(_, item)| tried.item(item))
            .fold(0, |bits, (place, _)| bits | 1 << place)
    }

    /// Whether every entry matches.
    pub fn all(&self, tried: &mut Tried<'_>) -> bool {
        self.items.iter().all(|item| tried.item(item))
    }
}

/// One request tried against the filters of a set, each of which is
/// tried once whoever asks for it.
#[derive(Debug)]
pub struct Tried<'a> {
    set: &'a Set,
    facts: Facts<'a>,
    /// Which of the first 64 filters have been tried, and which of those
    /// matched. One past them is tried again when it is asked for again.
    known: u64,
    matched: u64,
}

impl<'a> Tried<'a> {
    /// A request no filter has been tried on.
    pub fn new(set: &'a Set, facts: Facts<'a>) -> Self {
        Self {
            set,
            facts,
            known: 0,
            matched: 0,
        }
    }

    /// The same request, some filters of the same set already tried.
    pub fn known(set: &'a Set, facts: Facts<'a>, answers: &Answers) -> Self {
        let known = answers.known.load(Ordering::Acquire);

        Self {
            set,
            facts,
            known,
            matched: answers.matched.load(Ordering::Acquire),
        }
    }

    fn item(&mut self, item: &Item) -> bool {
        match item {
            Item::Always(answer) => *answer,
            Item::Slow(time) => self.facts.total.is_some_and(|total| total >= *time),
            Item::Status(class) => self
                .facts
                .status
                .is_some_and(|status| class.contains(&status)),
            Item::Path(pattern, of) => pattern.matches(self.facts.path(*of), false),
            Item::Filter(place) => self.filter(*place),
        }
    }

    fn filter(&mut self, place: usize) -> bool {
        let bit = u32::try_from(place)
            .ok()
            .and_then(|place| 1u64.checked_shl(place))
            .unwrap_or(0);

        if self.known & bit != 0 {
            return self.matched & bit != 0;
        }

        let set = self.set;
        let compiled = &set.filters[place];
        let answer = !compiled.circular && self.holds(compiled);
        self.known |= bit;

        if answer {
            self.matched |= bit;
        }

        answer
    }

    /// Whether every key of a filter holds, what costs least first.
    fn holds(&mut self, compiled: &Compiled) -> bool {
        let filter = &compiled.filter;
        let facts = self.facts;
        let one_of = |given: &[String], has: Option<&str>| {
            given.is_empty() || has.is_some_and(|has| given.iter().any(|value| value == has))
        };

        (filter.status.is_empty()
            || facts
                .status
                .is_some_and(|status| filter.status.iter().any(|range| range.contains(&status))))
            && filter
                .slower_than
                .is_none_or(|least| facts.total.is_some_and(|total| total >= least))
            && one_of(&filter.websocket_close, facts.websocket_close)
            && one_of(&filter.reasons, facts.reason)
            && one_of(&filter.apps, Some(facts.app))
            && one_of(&filter.virtual_hosts, Some(facts.virtual_host))
            && one_of(&filter.groups, Some(facts.group))
            && asks(
                &filter.client_classes,
                &filter.hosts,
                &filter.methods,
                facts.client_class,
                facts.hosts,
                facts.method,
            )
            && (filter.paths.is_empty()
                || filter
                    .paths
                    .iter()
                    .any(|pattern| pattern.matches(facts.path(compiled.path_of), filter.exact)))
            && (compiled.any_of.is_empty() || compiled.any_of.iter().any(|item| self.item(item)))
            && compiled.all_of.iter().all(|item| self.item(item))
            && !compiled.none_of.iter().any(|item| self.item(item))
    }
}

/// Whether a request satisfies the lists a `match` table gives, which a
/// requests rule, a worker group and a filter have alike (ADR 0033): each
/// that is given names the request's class, one of the names it may be
/// asked for by as its host, or its method.
pub fn asks(
    classes: &[String],
    hosts: &[String],
    methods: &[String],
    client_class: &str,
    has_hosts: [Option<&str>; 3],
    method: &str,
) -> bool {
    (classes.is_empty() || classes.iter().any(|name| name == client_class))
        && (hosts.is_empty()
            || hosts
                .iter()
                .any(|host| has_hosts.contains(&Some(host.as_str()))))
        && (methods.is_empty() || methods.iter().any(|name| name.eq_ignore_ascii_case(method)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(texts: &[&str]) -> Vec<Entry> {
        let texts: Vec<String> = texts.iter().map(|&text| text.to_owned()).collect();
        parse_list(&texts, Kind::Include).expect("a list")
    }

    fn request<'a>(status: u16, millis: u64) -> Facts<'a> {
        Facts {
            client_path: "/shop/api/items",
            app_path: "/api/items",
            method: "GET",
            status: Some(status),
            total: Some(Duration::from_millis(millis)),
            ..Facts::default()
        }
    }

    fn closed(close: &str) -> Facts<'_> {
        Facts {
            total: None,
            websocket_close: Some(close),
            ..request(101, 0)
        }
    }

    fn any(set: &Set, texts: &[&str], reach: Reach, of: PathOf, facts: Facts<'_>) -> bool {
        set.list(&Listed::all(entries(texts), reach, of))
            .any(&mut Tried::new(set, facts))
    }

    #[test]
    fn an_entry_is_a_name_a_slow_time_a_status_of_an_error_or_a_path() {
        assert_eq!(
            Entry::parse("slow:250ms").unwrap().asks,
            Asks::Slow(Duration::from_millis(250))
        );
        assert_eq!(
            Entry::parse("path:/café").unwrap().asks,
            Asks::Path(Pattern::parse("/caf%C3%A9").unwrap())
        );
        assert_eq!(
            Entry::parse("bots").unwrap().asks,
            Asks::Named("bots".to_owned())
        );

        for (text, statuses) in [
            ("http-errors:4xx", 400..=499),
            ("http-errors:5xx", 500..=599),
            ("http-errors:400", 400..=400),
            ("http-errors:404", 404..=404),
            ("http-errors:599", 599..=599),
        ] {
            assert_eq!(Entry::parse(text).unwrap().asks, Asks::HttpErrors(statuses));
        }

        for (text, says) in [
            ("", "is not a request filter's name"),
            ("Bots", "is not a request filter's name"),
            ("/healthz", "written path:/healthz"),
            ("status:404", "takes no value"),
            ("errors:5xx", "takes no value"),
            ("errors:5xx", "http-errors:STATUS"),
            ("http-errors:399", "one status from 400 to 599"),
            ("http-errors:600", "one status from 400 to 599"),
            ("http-errors:3xx", "one status from 400 to 599"),
            ("http-errors:500-503", "one status from 400 to 599"),
            ("http-errors:500-503", "a status key"),
            ("http-errors:404-404", "one status from 400 to 599"),
            ("http-errors:", "one status from 400 to 599"),
            ("slow:soon", "is not a duration"),
            ("path", "needs a pattern"),
            ("path:api", "is not a path from /"),
            ("path:/a*", "one whole segment"),
            ("path:/a%20b", "written as text"),
        ] {
            let error = Entry::parse(text).unwrap_err();
            assert!(error.contains(says), "{text}: {error}");
        }

        let list = |texts: &[&str], kind| {
            parse_list(
                &texts
                    .iter()
                    .map(|&text| text.to_owned())
                    .collect::<Vec<_>>(),
                kind,
            )
        };
        assert!(list(&["all"], Kind::Include).is_ok());
        assert!(list(&["none", "slow"], Kind::Include).is_err());
        assert!(list(&["all"], Kind::Other).is_err());
        assert!(list(&["slow", "errors"], Kind::Other).is_ok());
    }

    #[test]
    fn a_filter_takes_a_name_that_muru_gives_no_meaning() {
        assert!(check_name("shop-payments").is_ok());

        for name in ["errors", "slow", "all", "path", "Bots", "a_b", ""] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }

    #[test]
    fn a_status_is_a_number_a_range_or_a_class() {
        assert_eq!(parse_status("404"), Ok(404..=404));
        assert_eq!(parse_status("500-503"), Ok(500..=503));
        assert_eq!(parse_status("4xx"), Ok(400..=499));

        for text in [
            "", "99", "600", "503-500", "6xx", "xx", "+04", "4x", "40-41",
        ] {
            assert!(parse_status(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_filters_muru_defines() {
        let set = Set::default();
        let matches =
            |text: &str, facts| any(&set, &[text], Reach::Operator, PathOf::Client, facts);

        // A 404 and a 499, the client having left, are HTTP errors and the
        // two that `errors` leaves out.

        for (status, http, errors) in [
            (200, false, false),
            (399, false, false),
            (403, true, true),
            (404, true, false),
            (405, true, true),
            (499, true, false),
            (502, true, true),
        ] {
            assert_eq!(matches("errors", request(status, 5)), errors, "{status}");
            assert_eq!(matches("http-errors", request(status, 5)), http);
            assert_eq!(
                matches("http-errors:404", request(status, 5)),
                status == 404
            );
            assert!(!matches("websocket-errors", request(status, 5)));
        }

        for (status, client, server) in [
            (399, false, false),
            (400, true, false),
            (499, true, false),
            (500, false, true),
            (599, false, true),
        ] {
            assert_eq!(matches("http-errors:4xx", request(status, 5)), client);
            assert_eq!(matches("http-errors:5xx", request(status, 5)), server);
        }

        // A request that has no status yet is no error of either kind.

        let waiting = Facts {
            status: None,
            ..request(500, 5)
        };
        assert!(!matches("http-errors:5xx", waiting));

        for close in CLOSES {
            let is = !matches!(close, "normal" | "going_away");
            assert_eq!(matches("errors", closed(close)), is, "{close}");
            assert!(!matches("http-errors", closed(close)));
            assert!(!matches("http-errors:4xx", closed(close)));
            assert!(!matches("http-errors:5xx", closed(close)));

            // How long a socket was open is no slow request.

            assert!(!matches("slow", closed(close)));
            assert!(!matches("slow:0s", closed(close)));
        }

        assert!(!matches("slow", request(200, 999)));
        assert!(matches("slow", request(200, 1000)));
        assert!(matches("slow:200ms", request(200, 200)));
        assert!(matches("all", request(200, 0)));
        assert!(!matches("none", request(500, 5000)));

        // The path the list compares, and what a pattern covers of it.

        assert!(matches("path:/shop", request(200, 0)));
        assert!(!matches("path:/api", request(200, 0)));
        assert!(any(
            &set,
            &["path:/api"],
            Reach::Every,
            PathOf::Application,
            request(200, 0)
        ));
    }

    #[test]
    fn every_key_of_a_filter_holds() {
        let filter = Filter {
            name: "writes".to_owned(),
            paths: vec![Pattern::parse("/api").unwrap()],
            methods: vec!["POST".to_owned()],
            hosts: vec!["shop".to_owned()],
            client_classes: vec!["partner".to_owned()],
            groups: vec!["api".to_owned()],
            none_of: entries(&["slow"]),
            ..Filter::default()
        };
        let facts = Facts {
            method: "POST",
            hosts: [Some("shop.example.com"), Some("shop"), None],
            client_class: "partner",
            group: "api",
            ..request(200, 10)
        };
        let matches = |filter: &Filter, facts| {
            let filters = [filter.clone()];
            let set = Set::new(&[(Level::Project, &filters)]);
            any(&set, &["writes"], Reach::Every, PathOf::Application, facts)
        };

        assert!(matches(&filter, facts));

        for other in [
            Facts {
                method: "GET",
                ..facts
            },
            Facts {
                hosts: [Some("blog"), None, None],
                ..facts
            },
            Facts {
                client_class: "default",
                ..facts
            },
            Facts {
                group: "default",
                ..facts
            },
            Facts {
                app_path: "/apiary",
                ..facts
            },
            Facts {
                total: Some(SLOW),
                ..facts
            },
        ] {
            assert!(!matches(&filter, other), "{other:?}");
        }

        let exact = Filter {
            exact: true,
            ..filter.clone()
        };
        assert!(!matches(&exact, facts));
        assert!(matches(
            &exact,
            Facts {
                app_path: "/api/",
                ..facts
            }
        ));

        // What is not known of a request in flight does not match.

        let failed = Filter {
            name: "writes".to_owned(),
            status: vec![parse_status("5xx").expect("a class")],
            ..Filter::default()
        };
        assert!(!matches(
            &failed,
            Facts {
                status: None,
                ..facts
            }
        ));
    }

    #[test]
    fn a_name_means_the_outermost_definition_a_list_may_see() {
        let path = |name: &str, path: &str| Filter {
            name: name.to_owned(),
            paths: vec![Pattern::parse(path).unwrap()],
            ..Filter::default()
        };
        let naming = |name: &str, names: &[&str]| Filter {
            name: name.to_owned(),
            any_of: entries(names),
            ..Filter::default()
        };

        let node = [path("bots", "/shop"), path("probes", "/healthz")];
        let own = [path("mine", "/api"), naming("wide", &["probes", "mine"])];
        let project = [
            path("bots", "/none"),
            naming("crawl", &["bots"]),
            naming("reaching", &["probes", "mine"]),
        ];
        let set = Set::new(&[
            (Level::Project, &project),
            (Level::Operator, &node),
            (Level::Application, &own),
        ]);
        let list = |text: &str, reach| {
            set.list(&Listed::all(entries(&[text]), reach, PathOf::Application))
        };
        let missing = |text: &str, reach| -> Vec<String> {
            list(text, reach)
                .missing
                .into_iter()
                .flat_map(|missing| missing.names)
                .collect()
        };
        let facts = request(200, 0);

        // The node's `bots` replaces the project's, for its filters too,
        // and compares the client's path.

        for reach in [Reach::Operator, Reach::Every, Reach::Project] {
            assert!(list("bots", reach).any(&mut Tried::new(&set, facts)));
        }

        assert!(list("crawl", Reach::Project).any(&mut Tried::new(&set, facts)));

        // Each list sees what it may name, and a filter's own names are
        // seen from its level.

        assert_eq!(missing("mine", Reach::Operator), ["mine"]);
        assert_eq!(missing("probes", Reach::Project), ["probes"]);
        assert_eq!(missing("wide", Reach::Every), Vec::<String>::new());
        assert_eq!(missing("reaching", Reach::Every), ["mine", "probes"]);
        assert!(!list("reaching", Reach::Every).any(&mut Tried::new(&set, facts)));
        assert_eq!(
            set.names(Reach::Project),
            [
                "errors",
                "http-errors",
                "websocket-errors",
                "slow",
                "bots",
                "crawl",
                "reaching"
            ]
        );
    }

    #[test]
    fn a_circle_of_names_matches_nothing() {
        let naming = |name: &str, names: &[&str]| Filter {
            name: name.to_owned(),
            any_of: entries(names),
            ..Filter::default()
        };
        let filters = [
            naming("one", &["two", "errors"]),
            naming("two", &["one"]),
            naming("over", &["one", "slow"]),
        ];
        let set = Set::new(&[(Level::Project, &filters)]);
        let matches = |text: &str, facts| any(&set, &[text], Reach::Every, PathOf::Client, facts);

        assert_eq!(set.circular(), ["one", "two"]);
        assert!(!matches("one", request(500, 0)));
        assert!(!matches("two", request(500, 0)));
        assert!(!matches("over", request(500, 0)));
        assert!(matches("over", request(500, 2000)));
    }
}
