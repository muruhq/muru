//! The static entries a `muructl run` or a `muructl serve` serves
//! (section 4.9 of the specification, ADR 0108): the project's own, with
//! each layer above them laid by path prefix. An entry of a higher layer
//! takes the place of the entry with its prefix, whole, or is added.

use std::collections::BTreeMap;

use muru_config::StaticDir;

/// Static entries as layers have left them, each with where it was
/// written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Laid {
    /// The entries in force.
    pub entries: Vec<StaticDir>,
    /// For each entry, by its path as written: where it was written, and
    /// whether that is one machine's own, an option, a variable,
    /// muru.local.toml or the serve file, where a directory may be an
    /// absolute path.
    from: BTreeMap<String, (String, bool)>,
}

impl Laid {
    /// The entries of one table, all written in `source`.
    pub fn of(entries: &[StaticDir], source: &str, machine: bool) -> Self {
        let mut laid = Self::default();

        for entry in entries {
            laid.lay(entry.clone(), source, machine);
        }

        laid
    }

    /// Lay one entry over what is there: in place of the entry with its
    /// prefix, or added.
    pub fn lay(&mut self, entry: StaticDir, source: &str, machine: bool) {
        let key = muru_edge::routing::group_prefix(&entry.path);

        self.entries.retain(|other| {
            let same = muru_edge::routing::group_prefix(&other.path) == key;

            if same {
                self.from.remove(&other.path);
            }

            !same
        });

        self.from
            .insert(entry.path.clone(), (source.to_owned(), machine));
        self.entries.push(entry);
    }

    /// Lay every entry of `over` over what is there, each keeping where
    /// it was written.
    pub fn over(&mut self, over: &Laid) {
        for entry in &over.entries {
            let (source, machine) = over
                .from
                .get(&entry.path)
                .cloned()
                .unwrap_or_else(|| (String::new(), false));
            self.lay(entry.clone(), &source, machine);
        }
    }

    /// Where the entry with this path was written.
    pub fn source(&self, path: &str) -> &str {
        self.from
            .get(path)
            .map_or("", |(source, _)| source.as_str())
    }

    /// Whether the entry with this path is one machine's own, so its
    /// directory may be an absolute path.
    pub fn machine(&self, path: &str) -> bool {
        self.from.get(path).is_some_and(|(_, machine)| *machine)
    }

    /// The lines of `--print-config` when a layer above the project's
    /// own entries, those written in `project`, gave one: each entry in
    /// force with where it was written. The project's own are otherwise
    /// used as its file has them, which the report says of every table.
    pub fn lines(&self, project: &str) -> Vec<String> {
        if self
            .entries
            .iter()
            .all(|entry| self.source(&entry.path) == project)
        {
            return Vec::new();
        }

        self.entries
            .iter()
            .map(|entry| {
                format!(
                    "static {} serves {} ({}).",
                    entry.path,
                    entry.dir,
                    self.source(&entry.path)
                )
            })
            .collect()
    }
}

/// The short form of an option or a variable, `PREFIX=DIR`, as an entry:
/// one machine's, so the directory may be an absolute path.
pub fn parse_short(text: &str) -> Result<StaticDir, String> {
    let (prefix, directory) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not PREFIX=DIR, for example /static/=source:static"))?;

    let entry = StaticDir {
        path: prefix.trim().to_owned(),
        dir: directory.trim().to_owned(),
        ..Default::default()
    };

    muru_config::check_machine_static(std::slice::from_ref(&entry))?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, dir: &str) -> StaticDir {
        StaticDir {
            path: path.to_owned(),
            dir: dir.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn an_entry_takes_the_place_of_the_one_with_its_prefix_whole() {
        let mut laid = Laid::of(
            &[
                StaticDir {
                    fallback: Some("index.html".to_owned()),
                    ..entry("/assets/", "static:")
                },
                entry("/media/", "media:"),
            ],
            "the project",
            false,
        );

        // The prefix is the same with or without its trailing slash, and
        // the entry replaced leaves nothing of itself behind.

        laid.lay(entry("/assets", "/srv/assets"), "--static", true);

        assert_eq!(
            laid.entries,
            vec![entry("/media/", "media:"), entry("/assets", "/srv/assets")]
        );
        assert_eq!(laid.source("/assets"), "--static");
        assert!(laid.machine("/assets"));
        assert_eq!(laid.source("/media/"), "the project");
        assert!(!laid.machine("/media/"));
        assert_eq!(laid.source("/assets/"), "");

        // One set of layers over another keeps where each was written.

        let mut base = Laid::of(&[entry("/docs/", "docs")], "the project", false);
        base.over(&laid);
        assert_eq!(base.entries.len(), 3);
        assert_eq!(base.source("/assets"), "--static");
        assert_eq!(
            base.lines("the project")[0],
            "static /docs/ serves docs (the project)."
        );
        assert_eq!(
            base.lines("the project")[2],
            "static /assets serves /srv/assets (--static)."
        );

        // Entries that are all the project's own need no lines.

        let own = Laid::of(&[entry("/docs/", "docs")], "the project", false);
        assert!(own.lines("the project").is_empty());
    }

    #[test]
    fn the_short_form_may_name_an_absolute_directory() {
        assert_eq!(
            parse_short("/assets/=/srv/assets"),
            Ok(entry("/assets/", "/srv/assets"))
        );
        assert_eq!(
            parse_short(" /assets/ = static:app "),
            Ok(entry("/assets/", "static:app"))
        );
        assert!(parse_short("/assets/").unwrap_err().contains("PREFIX=DIR"));
        assert!(parse_short("/=x").unwrap_err().contains("static prefix"));
    }
}
