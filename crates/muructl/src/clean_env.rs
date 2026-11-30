//! A clean environment for `muructl run` and `muructl serve` (design
//! specification section 8.7.4, issue 1052): whether the application's
//! processes start from the base a daemon gives a release and what
//! `pass_env` names, in place of everything muructl was started with.
//! The base and the patterns are the daemon's own code
//! (`muru_controller::commands`); this module says which settings a run
//! has and works the base out once for every process it starts.

/// The variables `muructl serve` sets for everything it runs (section
/// 13.9), which a clean environment keeps.
pub const SERVE_SET: &[&str] = &["UV_OFFLINE", "UV_PYTHON_DOWNLOADS"];

/// What a run's or a serve's processes start from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Start {
    /// Whether they start from a clean environment.
    pub clean: bool,
    /// The names and `PREFIX*` patterns a clean environment lets
    /// through, every layer's together.
    pub pass: Vec<String>,
    /// Whether this is `muructl serve`, whose own variables for what it
    /// runs are kept.
    pub serve: bool,
}

impl Start {
    /// The settings checked: a `pass_env` entry that is not well formed
    /// is refused, whether or not the list is applied.
    pub fn checked(self) -> anyhow::Result<Self> {
        muru_controller::commands::check_pass_env(&self.pass).map_err(anyhow::Error::msg)?;
        Ok(self)
    }

    /// What the processes start from when the environment is clean: the
    /// base and what `pass_env` names, of muructl's own environment;
    /// none when everything is passed on.
    pub fn base(&self) -> Option<Vec<(String, String)>> {
        self.base_of(std::env::vars())
    }

    /// `base`, from `variables` as muructl's environment.
    fn base_of(
        &self,
        variables: impl IntoIterator<Item = (String, String)>,
    ) -> Option<Vec<(String, String)>> {
        if !self.clean {
            return None;
        }

        let variables: Vec<(String, String)> = variables.into_iter().collect();

        let kept: Vec<(String, String)> = variables
            .iter()
            .filter(|(name, _)| self.serve && SERVE_SET.contains(&name.as_str()))
            .cloned()
            .collect();

        let passed =
            muru_controller::commands::passed_from_daemon(variables, &self.pass, None, None);

        Some(muru_controller::commands::over_base(&passed, kept))
    }

    /// The line a run or a serve prints at start when the environment is
    /// clean: how many variables `pass_env` passed.
    pub fn line(&self) -> Option<String> {
        self.line_of(std::env::vars().collect())
    }

    /// `line`, from `variables` as muructl's environment.
    fn line_of(&self, variables: Vec<(String, String)>) -> Option<String> {
        if !self.clean {
            return None;
        }

        // What the list passed is what the base alone would not have.

        let with = muru_controller::commands::passed_from_daemon(
            variables.iter().cloned(),
            &self.pass,
            None,
            None,
        );
        let without = muru_controller::commands::passed_from_daemon(variables, &[], None, None);

        Some(match with.len().saturating_sub(without.len()) {
            0 => "clean environment: no variables passed by pass_env".to_owned(),
            1 => "clean environment: 1 variable passed by pass_env".to_owned(),
            count => format!("clean environment: {count} variables passed by pass_env"),
        })
    }

    /// What `--print-config` says of a list that is not applied.
    pub fn not_applied(&self) -> Option<String> {
        (!self.clean && !self.pass.is_empty()).then(|| {
            "pass_env is not applied: clean_env is off, so the application starts with every \
             variable muructl has."
                .to_owned()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Vec<(String, String)> {
        [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/me"),
            ("LC_ALL", "C"),
            ("DATABASE_URL", "postgres://db/shop"),
            ("AWS_REGION", "ap-southeast-2"),
            ("AWS_PROFILE", "shop"),
            ("EDITOR", "vi"),
            ("MURU_STATE_DIR", "/tmp/state"),
            ("UV_OFFLINE", "1"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec()
    }

    fn names(base: Option<Vec<(String, String)>>) -> Option<Vec<String>> {
        base.map(|base| {
            let mut names: Vec<String> = base.into_iter().map(|(name, _)| name).collect();
            names.sort();
            names
        })
    }

    #[test]
    fn a_clean_environment_is_the_base_and_what_the_list_names() {
        let start = Start {
            clean: true,
            pass: vec![
                "DATABASE_URL".to_owned(),
                "AWS_*".to_owned(),
                "NOT_SET".to_owned(),
            ],
            serve: false,
        };

        assert_eq!(
            names(start.base_of(shell())).unwrap(),
            [
                "AWS_PROFILE",
                "AWS_REGION",
                "DATABASE_URL",
                "HOME",
                "LC_ALL",
                "PATH"
            ]
        );
        assert_eq!(
            start.line_of(shell()).as_deref(),
            Some("clean environment: 3 variables passed by pass_env")
        );
        assert_eq!(start.not_applied(), None);

        // With no list the base alone, and serve's own variables for what
        // it runs under a serve.

        let bare = Start {
            clean: true,
            ..Start::default()
        };
        assert_eq!(
            names(bare.base_of(shell())).unwrap(),
            ["HOME", "LC_ALL", "PATH"]
        );
        assert_eq!(
            bare.line_of(shell()).as_deref(),
            Some("clean environment: no variables passed by pass_env")
        );

        let serve = Start {
            serve: true,
            ..bare
        };
        assert_eq!(
            names(serve.base_of(shell())).unwrap(),
            ["HOME", "LC_ALL", "PATH", "UV_OFFLINE"]
        );
    }

    #[test]
    fn a_list_without_clean_env_passes_everything_and_says_so() {
        let start = Start {
            clean: false,
            pass: vec!["DATABASE_URL".to_owned()],
            serve: false,
        };

        assert_eq!(start.base_of(shell()), None);
        assert_eq!(start.line_of(shell()), None);
        assert!(
            start
                .not_applied()
                .is_some_and(|note| note.starts_with("pass_env is not applied"))
        );
        assert_eq!(Start::default().not_applied(), None);
    }

    #[test]
    fn an_entry_that_is_not_well_formed_is_refused() {
        let refused = |entry: &str| {
            Start {
                pass: vec![entry.to_owned()],
                ..Start::default()
            }
            .checked()
            .unwrap_err()
            .to_string()
        };

        assert!(refused("*").starts_with("pass_env: \"*\" is not"));
        assert!(refused("MURU_APP").contains("Muru sets itself"));
        assert!(
            Start {
                pass: vec!["AWS_*".to_owned()],
                ..Start::default()
            }
            .checked()
            .is_ok()
        );
    }
}
