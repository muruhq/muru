//! The request filters of a run or a serve (design specification section
//! 11.2, ADR 0148), which has no daemon to give them to its edge: the
//! levels its files define, what names them, and what is said of a name
//! that nothing defines.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use muru_common::filters::{Filter, Listed, Own};
use muru_controller::filters::{Defines, Filters, replaced};
use muru_edge::access::AccessLog;

use crate::Serving;
use crate::serve::ServeFilters;

/// The filters every level of a run's or a serve's files defines.
#[derive(Debug, Clone, Default)]
pub struct Levels {
    /// The operator's, of a serve alone.
    operator: Vec<Filter>,
    /// The application's and the project's.
    own: Own,
    /// A line for each filter that a level above replaces.
    replaced: Vec<String>,
}

impl Levels {
    /// Those of a serve, whose files gave `filters`.
    pub fn of_serve(filters: &ServeFilters) -> Self {
        let own = Own {
            application: filters.application.clone(),
            project: Vec::new(),
        };

        let operator = Defines {
            filters: filters.operator.clone(),
            definition: format!("the definition in {}", filters.file),
            by: filters.file.clone(),
        };

        Self::laid(Some(operator), own, crate::serve::PROJECT_SERVE_FILE)
    }

    /// The levels over each other, `file` being the one that defines the
    /// application's own.
    fn laid(operator: Option<Defines>, own: Own, file: &str) -> Self {
        let of_operator = operator
            .as_ref()
            .map(|operator| operator.filters.clone())
            .unwrap_or_default();

        let levels: Vec<Defines> = operator
            .into_iter()
            .chain([
                Defines {
                    filters: own.application.clone(),
                    definition: format!("the definition in {file}"),
                    by: file.to_owned(),
                },
                Defines {
                    filters: own.project.clone(),
                    definition: "the project's definition".to_owned(),
                    by: "the project".to_owned(),
                },
            ])
            .collect();

        Self {
            replaced: replaced(&levels, ""),
            operator: of_operator,
            own,
        }
    }

    /// These filters with the access log's lists as `serving` has them.
    fn with(&self, app: &str, release: &str, lists: &[Vec<Listed>; 2]) -> Filters {
        let releases = BTreeMap::from([(release.to_owned(), self.own.clone())]);

        Filters::of_run(
            app,
            muru_common::filters::Levels {
                node: self.operator.clone(),
                apps: BTreeMap::from([(app.to_owned(), releases)]),
            },
            &lists[0],
            &lists[1],
        )
    }

    /// What a start says of them: a line for each that a level above
    /// replaces, and a warning for each name that nothing defines.
    pub fn report(&self, serving: &Serving) -> Vec<String> {
        // The names are the same whatever the application is called.

        let filters = self.with("run", "r1", &lists(serving));

        self.replaced
            .iter()
            .cloned()
            .chain(
                filters
                    .problems()
                    .into_iter()
                    .map(|problem| format!("warning: {}", problem.line)),
            )
            .collect()
    }

    /// The lines of the settings' report: each filter with what it
    /// matches and the level that defines it, then what a start says.
    pub fn notes(&self, serving: &Serving) -> Vec<String> {
        let listed = self.with("run", "r1", &lists(serving)).listed("");

        listed
            .filters
            .iter()
            .filter(|filter| filter.level != "muru")
            .map(|filter| {
                let by = match filter.level.as_str() {
                    "node" => "the operator's",
                    "project" => "the project's",
                    _ => "the application's",
                };

                format!(
                    "request filter {}: {} ({by}).",
                    filter.name, filter.definition
                )
            })
            .chain(
                self.report(serving)
                    .into_iter()
                    .map(|line| format!("{line}.")),
            )
            .collect()
    }
}

/// The access log's lists, each entry with what it may name.
fn lists(serving: &Serving) -> [Vec<Listed>; 2] {
    serving
        .project_lists
        .listed(&serving.access_log, &serving.access_log_exclude)
}

/// How many releases' filters are kept: the one that serves, and the one
/// before it, whose requests in flight still finish.
const RELEASES: usize = 2;

/// The filters in force of a run or a serve.
pub struct InForce {
    log: Arc<AccessLog>,
    app: String,
    lists: [Vec<Listed>; 2],
    /// Each release with what its settings define, the newest last.
    releases: Mutex<Vec<(String, Levels)>>,
}

impl InForce {
    /// None yet, for the access log `log` of the application `app`.
    pub fn new(log: Arc<AccessLog>, app: &str, serving: &Serving) -> Self {
        Self {
            log,
            app: app.to_owned(),
            lists: lists(serving),
            releases: Mutex::default(),
        }
    }

    /// The release `release` serves from now on, with the filters
    /// `levels`. The operator's are the same for every release.
    pub fn put(&self, release: &str, levels: &Levels) {
        {
            let mut releases = self.releases.lock().expect("filters poisoned");
            releases.push((release.to_owned(), levels.clone()));
            let over = releases.len().saturating_sub(RELEASES);
            releases.drain(..over);
        }

        let mut choices = self.log.choices();
        choices.filters = self.filters().levels;
        self.log.set_choices(choices);
    }

    /// What is defined, and what names it.
    pub fn filters(&self) -> Filters {
        let releases = self.releases.lock().expect("filters poisoned");
        let operator = releases
            .last()
            .map(|(_, levels)| levels.operator.clone())
            .unwrap_or_default();
        let own = releases
            .iter()
            .map(|(release, levels)| (release.clone(), levels.own.clone()))
            .collect();

        Filters::of_run(
            &self.app,
            muru_common::filters::Levels {
                node: operator,
                apps: BTreeMap::from([(self.app.clone(), own)]),
            },
            &self.lists[0],
            &self.lists[1],
        )
    }
}
