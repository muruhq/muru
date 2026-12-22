//! Named deployments (design specification section 10.13, ADR 0080):
//! which deployment owns each object an apply creates, what the files of
//! an apply declare for each, and how far a prune reaches.
//!
//! A deployment is a named set of objects applied, pruned and removed
//! together. Files name theirs with a `deployment` key. A file without
//! one that declares exactly one application belongs to that
//! application's deployment, which is named for it unless another already
//! owns it, as an application `muructl deploy` makes does (ADR 0123);
//! any other file without a key belongs to `default`, which holds only
//! what nothing else claims. Names stay node-wide: ownership says who may
//! change a thing, not who may refer to it.

use std::collections::{BTreeMap, BTreeSet};

use muru_config::Document;

use crate::store::Store;

/// The deployment of what nothing else claims: a file with no
/// `deployment` key that declares no application or several, and an
/// application a command made that no deploy has yet moved. It always
/// exists.
pub const DEFAULT: &str = "default";

/// The kinds of object a deployment owns. An application's releases and
/// settings go with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// An application.
    App,
    /// A virtual host.
    Host,
    /// A route, by its host and its key within it.
    Route,
    /// An upstream.
    Upstream,
    /// A service.
    Service,
    /// An overlay.
    Overlay,
    /// A client class.
    ClientClass,
    /// A request filter.
    RequestFilter,
    /// A rate limit.
    RateLimit,
    /// A condition.
    Condition,
}

impl Kind {
    /// Every kind.
    pub const ALL: [Kind; 10] = [
        Kind::App,
        Kind::Host,
        Kind::Route,
        Kind::Upstream,
        Kind::Service,
        Kind::Overlay,
        Kind::ClientClass,
        Kind::RequestFilter,
        Kind::RateLimit,
        Kind::Condition,
    ];

    /// The kind as the store keeps it and a message names it.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::Host => "host",
            Kind::Route => "route",
            Kind::Upstream => "upstream",
            Kind::Service => "service",
            Kind::Overlay => "overlay",
            Kind::ClientClass => "client_class",
            Kind::RequestFilter => "request_filter",
            Kind::RateLimit => "rate_limit",
            Kind::Condition => "condition",
        }
    }

    /// The kind the store kept, none for one this version does not know.
    pub fn parse(text: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// A route as ownership names it: its host and its key within the host.
pub fn route_key(host: &str, key: &str) -> String {
    format!("{host} {key}")
}

/// Which deployment owns each object, by kind and name. An object that is
/// not here belongs to `default`.
pub type Owners = BTreeMap<(Kind, String), String>;

/// The deployment recorded for an object, none for one of `default`. An
/// overlay that stands for an application's schedule (`APP.NAME`), or
/// that `muructl scale` made for one (`APP:scale`), is no object of its
/// own in any file: it goes with its application.
pub fn owner_in<'a>(owners: &'a Owners, kind: Kind, key: &str) -> Option<&'a String> {
    if kind == Kind::Overlay
        && let Some((app, _)) = key.split_once(['.', ':'])
    {
        return owners.get(&(Kind::App, app.to_owned()));
    }

    owners.get(&(kind, key.to_owned()))
}

/// How far the removals of an apply reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Prune {
    /// Nothing is removed.
    #[default]
    No,
    /// What the deployments the files name own and the files no longer
    /// declare, except that an object `default` would lose refuses the
    /// apply (ADR 0123): `default` is shared by files that do not know
    /// of each other.
    Files,
    /// The same, with `default` reached when the files name it.
    Default,
    /// The same in every deployment, those the files never name among
    /// them, so the files are the whole of what the daemon serves.
    All,
}

impl Prune {
    /// Whether anything is removed.
    pub fn any(self) -> bool {
        self != Prune::No
    }
}

/// How a file came by its deployment (ADR 0123).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Its `deployment` key names it.
    Key,
    /// It has no key and declares only this application, which is new or
    /// was `default`'s, so the deployment is named for it.
    Automatic(String),
    /// It has no key and declares only this application, which a named
    /// deployment owns already and stays in.
    Kept(String),
    /// It has no key and declares no application, or several.
    Default(usize),
}

/// One file of an apply, or the files that share a `deployment` key, and
/// the deployment it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filed {
    /// Where the file is, as its reader named it; empty when it did not.
    pub path: String,
    /// The deployment.
    pub name: String,
    /// How the deployment was chosen.
    pub origin: Origin,
}

impl Filed {
    /// The deployment and where it came from, as an apply reports it.
    pub fn line(&self) -> String {
        let why = match &self.origin {
            Origin::Key => "the file's deployment key".to_owned(),
            Origin::Automatic(app) => {
                format!("automatic: the file declares only the application {app}")
            }
            Origin::Kept(app) if *app == self.name => {
                format!("automatic: the file declares only the application {app}")
            }
            Origin::Kept(app) => format!("kept: the application {app} belongs to it"),
            Origin::Default(0) => {
                "the file has no deployment key and declares no application".to_owned()
            }
            Origin::Default(apps) => {
                format!("the file has no deployment key and declares {apps} applications")
            }
        };

        format!("deployment {} ({why})", self.name)
    }
}

/// The deployment of an application with no `deployment` key to place
/// it (ADR 0123): the named deployment that owns it already, else one of
/// its own name.
pub fn automatic(app: &str, owned: &Owners) -> (String, Origin) {
    match owned.get(&(Kind::App, app.to_owned())) {
        Some(owner) => (owner.clone(), Origin::Kept(app.to_owned())),
        None => (app.to_owned(), Origin::Automatic(app.to_owned())),
    }
}

/// The deployment that owns the application `app`, which
/// `${app:deployment}` stands for in its templates (issue 1246): the
/// named deployment recorded for it, else `default` for one the store
/// holds, else the one of its own name it is given when it is first
/// deployed with nothing to place it.
pub fn of_app(store: &Store, app: &str) -> String {
    let object = (Kind::App, app.to_owned());

    match stored(store).remove(&object) {
        Some(owner) => owner,
        None if stored_objects(store).contains(&object) => DEFAULT.to_owned(),
        None => app.to_owned(),
    }
}

/// What the files of one apply declare: every table as one document, the
/// deployment of each object in it, and the deployments the files name.
#[derive(Debug, Clone, Default)]
pub struct Declared {
    /// Every file's tables together, without the `deployment` keys.
    pub document: Document,
    /// The deployment each declared object belongs to, `default` for one
    /// of a file with no key.
    pub owners: Owners,
    /// The deployments the files belong to, `default` among them when a
    /// file with no key declares no application or several.
    pub named: BTreeSet<String>,
    /// Each file with its deployment and how it was chosen.
    pub filed: Vec<Filed>,
    /// The file that declares each object of `default`, where its reader
    /// named the file.
    pub files: BTreeMap<(Kind, String), String>,
}

impl Declared {
    /// One document, all of it `default`'s, whatever it declares.
    pub fn of_default(mut document: Document) -> Declared {
        document.deployment = Some(DEFAULT.to_owned());
        fold(vec![(document, String::new())], &Owners::new()).unwrap_or_default()
    }

    /// The deployment a declared object belongs to.
    pub fn owner(&self, kind: Kind, key: &str) -> &str {
        self.owners
            .get(&(kind, key.to_owned()))
            .map_or(DEFAULT, String::as_str)
    }
}

/// The objects a document declares, by kind and name.
pub fn objects(document: &Document) -> Vec<(Kind, String)> {
    let mut found = Vec::new();
    found.extend(document.app.keys().map(|name| (Kind::App, name.clone())));
    found.extend(document.host.keys().map(|name| (Kind::Host, name.clone())));
    found.extend(
        document
            .route
            .iter()
            .map(|route| (Kind::Route, route_key(&route.host, &route.key()))),
    );
    found.extend(
        document
            .upstream
            .keys()
            .map(|name| (Kind::Upstream, name.clone())),
    );
    found.extend(
        document
            .service
            .keys()
            .map(|name| (Kind::Service, name.clone())),
    );
    found.extend(
        document
            .overlay
            .keys()
            .map(|name| (Kind::Overlay, name.clone())),
    );
    found.extend(
        document
            .client_class
            .iter()
            .map(|class| (Kind::ClientClass, class.name.clone())),
    );
    found.extend(
        document
            .request_filter
            .iter()
            .map(|filter| (Kind::RequestFilter, filter.name.clone())),
    );
    found.extend(
        document
            .rate_limit
            .keys()
            .map(|name| (Kind::RateLimit, name.clone())),
    );
    found.extend(
        document
            .condition
            .keys()
            .map(|name| (Kind::Condition, name.clone())),
    );
    found
}

/// Fold the documents of an apply, each with the path of its file, into
/// what they declare together. A document with a `deployment` key belongs
/// to that deployment; one without that declares exactly one application
/// to the deployment `owned` records for the application, else one of
/// the application's name; any other to `default`. An object two
/// deployments declare is refused, as is a deployment name that is not a
/// name.
pub fn fold(documents: Vec<(Document, String)>, owned: &Owners) -> Result<Declared, String> {
    let mut declared = Declared::default();
    let alone = documents.len() == 1;

    for (mut document, path) in documents {
        let (name, origin) = match (document.deployment.take(), document.app.len()) {
            (Some(name), _) => (name, Origin::Key),
            (None, 1) => automatic(document.app.keys().next().expect("one application"), owned),
            (None, apps) => (DEFAULT.to_owned(), Origin::Default(apps)),
        };

        // The key is muructl deploy's (issue 1206): an apply does
        // nothing with it, and it is no part of desired state.

        document.snapshot = None;

        if !crate::model::valid_name(&name) {
            return Err(format!(
                "{name:?} is not a valid deployment name: lowercase letters, digits and hyphens, \
                 up to 63 characters"
            ));
        }

        for (kind, key) in objects(&document) {
            // An application's releases may be in several files of its
            // deployment, so the same deployment naming it again is no
            // clash; the document's own merge refuses what is.

            if let Some(other) = declared.owners.get(&(kind, key.clone()))
                && *other != name
            {
                return Err(format!(
                    "{} {key} is declared in the deployments {other} and {name}; an object \
                     belongs to one",
                    kind.as_str()
                ));
            }

            if name == DEFAULT && !path.is_empty() {
                declared.files.insert((kind, key.clone()), path.clone());
            }

            declared.owners.insert((kind, key), name.clone());
        }

        declared.named.insert(name.clone());
        declared.filed.push(Filed { path, name, origin });

        // Folding keeps the tables of applied files. A table of the
        // daemon's own, which an apply refuses, is refused here, where
        // it is still there to see.

        if let Some(table) = document.daemon_tables().first()
            && !alone
        {
            return Err(format!(
                "{table} is part of the daemon's own configuration, which muructl apply does \
                 not change: put it in the daemon's configuration file and run muructl daemon \
                 reload"
            ));
        }

        if alone {
            declared.document = document;
        } else {
            declared.document.merge(document).map_err(|error| {
                match declared.filed.last().map(|filed| filed.path.as_str()) {
                    Some(path) if !path.is_empty() => format!("{path}: {error}"),
                    _ => error,
                }
            })?;
        }
    }

    if declared.named.is_empty() {
        declared.named.insert(DEFAULT.to_owned());
    }

    Ok(declared)
}

/// Keep of an exported document only what the deployment `name` owns, and
/// give it the deployment's key, `default`'s too: a file with no key that
/// declares one application would be applied back as that application's
/// deployment (ADR 0123).
pub fn keep(document: &mut Document, owners: &Owners, name: &str) {
    let ours =
        |kind: Kind, key: &str| owner_in(owners, kind, key).map_or(DEFAULT, String::as_str) == name;

    document.app.retain(|key, _| ours(Kind::App, key));
    document.host.retain(|key, _| ours(Kind::Host, key));
    document
        .route
        .retain(|route| ours(Kind::Route, &route_key(&route.host, &route.key())));
    document.upstream.retain(|key, _| ours(Kind::Upstream, key));
    document.service.retain(|key, _| ours(Kind::Service, key));
    document.overlay.retain(|key, _| ours(Kind::Overlay, key));
    document
        .client_class
        .retain(|class| ours(Kind::ClientClass, &class.name));
    document
        .request_filter
        .retain(|filter| ours(Kind::RequestFilter, &filter.name));
    document
        .rate_limit
        .retain(|key, _| ours(Kind::RateLimit, key));
    document
        .condition
        .retain(|key, _| ours(Kind::Condition, key));
    document.deployment = Some(name.to_owned());
}

/// The objects the store holds, by kind and name.
pub fn stored_objects(store: &Store) -> BTreeSet<(Kind, String)> {
    let mut found = BTreeSet::new();
    found.extend(
        store
            .apps()
            .unwrap_or_default()
            .into_iter()
            .map(|app| (Kind::App, app.name)),
    );
    found.extend(
        store
            .hosts()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| (Kind::Host, name)),
    );
    found.extend(
        store
            .routes()
            .unwrap_or_default()
            .into_iter()
            .map(|route| (Kind::Route, route_key(&route.host, &route.key()))),
    );
    found.extend(
        store
            .upstreams()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| (Kind::Upstream, name)),
    );
    found.extend(
        store
            .services()
            .unwrap_or_default()
            .into_iter()
            .map(|stored| (Kind::Service, stored.name)),
    );
    found.extend(
        store
            .overlays()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| (Kind::Overlay, name)),
    );
    found.extend(
        store
            .client_classes()
            .unwrap_or_default()
            .into_iter()
            .map(|(_, class)| (Kind::ClientClass, class.name)),
    );
    found.extend(
        store
            .request_filters()
            .unwrap_or_default()
            .into_iter()
            .map(|filter| (Kind::RequestFilter, filter.name)),
    );
    found.extend(
        store
            .rate_limits()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| (Kind::RateLimit, name)),
    );
    found.extend(
        store
            .conditions()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| (Kind::Condition, name)),
    );
    found
}

/// Who owns what the store holds: the named deployment recorded for each
/// object that is still there. An object with no record is `default`'s.
pub fn stored(store: &Store) -> Owners {
    let there = stored_objects(store);

    store
        .ownership()
        .unwrap_or_default()
        .into_iter()
        .filter(|(object, _)| there.contains(object))
        .collect()
}

/// Where an application with no `deployment` key to place it stays
/// (ADR 0123): the named deployment recorded for each object, as
/// [`stored`] gives it, and `default` for each application a file
/// declared there, which a deploy or a file with no key then leaves in
/// `default`, where its file put it.
pub fn placed(store: &Store) -> Owners {
    let mut owners = stored(store);
    let there = stored_objects(store);

    for (object, _) in store.declared_files().unwrap_or_default() {
        if object.0 == Kind::App && there.contains(&object) && !owners.contains_key(&object) {
            owners.insert(object, DEFAULT.to_owned());
        }
    }

    owners
}

/// A deployment and what it holds, for `muructl deployment list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// The applications it owns.
    pub apps: Vec<String>,
    /// How many hosts it owns.
    pub hosts: usize,
    /// How many routes.
    pub routes: usize,
    /// How many of anything else: upstreams, overlays, classes, limits
    /// and conditions.
    pub others: usize,
}

/// Every deployment with what it holds, by name. `default` is always
/// among them.
pub fn list(store: &Store) -> BTreeMap<String, Summary> {
    let owners = stored(store);
    let mut found: BTreeMap<String, Summary> = BTreeMap::new();
    found.entry(DEFAULT.to_owned()).or_default();

    for (kind, key) in stored_objects(store) {
        let owner = owner_in(&owners, kind, &key)
            .cloned()
            .unwrap_or_else(|| DEFAULT.to_owned());
        let summary = found.entry(owner).or_default();

        match kind {
            Kind::App => summary.apps.push(key),
            Kind::Host => summary.hosts += 1,
            Kind::Route => summary.routes += 1,
            _ => summary.others += 1,
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: &str) -> Document {
        Document::parse(text).unwrap()
    }

    #[test]
    fn files_are_folded_a_deployment_at_a_time() {
        let shop = document(
            "deployment = 'shop'\n[app.shop.release.r1]\nsource = '/srv/shop'\n\
             [host.shop]\nnames = ['shop.test']\n[[route]]\nhost = 'shop'\napp = 'shop'\n",
        );
        let plain = document("[host.plain]\nnames = ['plain.test']\n");
        let none = Owners::new();
        let filed = |document: Document| (document, String::new());
        let declared = fold(
            vec![filed(shop), (plain, "/srv/hosts.toml".to_owned())],
            &none,
        )
        .unwrap();

        assert_eq!(declared.document.app.len(), 1);
        assert_eq!(declared.document.deployment, None);
        assert_eq!(declared.owner(Kind::App, "shop"), "shop");
        assert_eq!(declared.owner(Kind::Route, "shop /"), "shop");
        assert_eq!(declared.owner(Kind::Host, "plain"), DEFAULT);
        assert_eq!(
            declared
                .named
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["default", "shop"]
        );
        assert_eq!(
            declared.files.get(&(Kind::Host, "plain".to_owned())),
            Some(&"/srv/hosts.toml".to_owned())
        );
        assert_eq!(
            declared.filed[1].line(),
            "deployment default (the file has no deployment key and declares no application)"
        );

        // ADR 0123: a file with no key that declares one application is
        // that application's deployment, with everything else in it; the
        // deployment that owns the application already keeps it; and a
        // file with several applications is default's.

        let blog = "[app.blog.release.r1]\nsource = '/srv/blog'\n[host.blog]\nnames = ['b.test']\n";
        let declared = fold(vec![filed(document(blog))], &none).unwrap();
        assert_eq!(declared.owner(Kind::App, "blog"), "blog");
        assert_eq!(declared.owner(Kind::Host, "blog"), "blog");
        assert!(declared.files.is_empty());
        assert_eq!(
            declared.filed[0].line(),
            "deployment blog (automatic: the file declares only the application blog)"
        );

        let owned = Owners::from([((Kind::App, "blog".to_owned()), "site".to_owned())]);
        let declared = fold(vec![filed(document(blog))], &owned).unwrap();
        assert_eq!(declared.owner(Kind::Host, "blog"), "site");
        assert_eq!(
            declared.filed[0].line(),
            "deployment site (kept: the application blog belongs to it)"
        );

        let two = format!("{blog}[app.shop.release.r1]\nsource = '/srv/shop'\n");
        let declared = fold(vec![filed(document(&two))], &none).unwrap();
        assert_eq!(declared.owner(Kind::App, "blog"), DEFAULT);
        assert_eq!(declared.filed[0].origin, Origin::Default(2));
        assert_eq!(
            Declared::of_default(document(blog)).owner(Kind::App, "blog"),
            DEFAULT
        );

        // Two files with no key, each with its application, are two
        // deployments.

        let declared = fold(
            vec![
                filed(document(blog)),
                filed(document("[app.shop.release.r1]\nsource = '/srv/shop'\n")),
            ],
            &none,
        )
        .unwrap();
        assert_eq!(declared.owner(Kind::App, "blog"), "blog");
        assert_eq!(declared.owner(Kind::App, "shop"), "shop");

        // An object belongs to one deployment, and a name is a name.

        let again = document("deployment = 'store'\n[host.shop]\nnames = ['store.test']\n");
        let shop = document("deployment = 'shop'\n[host.shop]\nnames = ['shop.test']\n");
        assert_eq!(
            fold(vec![filed(shop), filed(again)], &none).unwrap_err(),
            "host shop is declared in the deployments shop and store; an object belongs to one"
        );
        assert!(
            fold(vec![filed(document("deployment = 'Not A Name'\n"))], &none)
                .unwrap_err()
                .contains("is not a valid deployment name")
        );
    }
}
