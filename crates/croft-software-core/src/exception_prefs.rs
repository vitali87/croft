//! A workspace's choice of which exceptions pause the debugger (#975): kept
//! with its saved session, and resolved against the filters an adapter offers.

/// The ids adapters give their "break where an exception is thrown, caught
/// or not" filter (#1426): debugpy `raised`, js-debug and netcoredbg `all`,
/// java `caught`. First offered wins.
pub const RAISED_FILTER_IDS: &[&str] = &["raised", "all", "caught"];

/// lldb-dap and CodeLLDB split "break on throw" per language: C++
/// `cpp_throw`, Objective-C `objc_throw`, Swift `swift_throw`. Every one
/// offered is turned on, so Objective-C(++) `@throw` stops too.
pub const THROW_FILTER_IDS: &[&str] = &["cpp_throw", "objc_throw", "swift_throw"];

/// The filter ids that mean "break on raised exceptions" among those an
/// adapter offers; `None` when it offers none of them.
pub fn raised_filter_ids(offered: &[(String, bool)]) -> Option<Vec<String>> {
    let has = |id: &str| offered.iter().any(|(o, _)| o == id);
    if let Some(id) = RAISED_FILTER_IDS.iter().find(|id| has(id)) {
        return Some(vec![id.to_string()]);
    }
    let throws: Vec<String> = THROW_FILTER_IDS
        .iter()
        .filter(|id| has(id))
        .map(|id| id.to_string())
        .collect();
    (!throws.is_empty()).then_some(throws)
}

/// Adapters with a single switch for raised exceptions share the same
/// choice. LLDB's individual language filters stay independently editable.
pub fn is_raised_filter_id(id: &str) -> bool {
    RAISED_FILTER_IDS.contains(&id)
}

/// Unset options keep the adapter's defaults and the launch's own filters
/// (notably pytest's `userUnhandled`). Only explicit user choices persist.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExceptionPrefs {
    pub raised: Option<bool>,
    pub uncaught: Option<bool>,
    pub overrides: std::collections::BTreeMap<String, bool>,
}

impl ExceptionPrefs {
    pub fn is_empty(&self) -> bool {
        self.raised.is_none() && self.uncaught.is_none() && self.overrides.is_empty()
    }

    /// Alt+F9 changes all throw filters together. A later click can change
    /// one language's checkbox while leaving the others alone.
    pub fn set_raised(&mut self, on: bool) {
        self.raised = Some(on);
        self.overrides
            .retain(|id, _| !THROW_FILTER_IDS.contains(&id.as_str()));
    }

    pub fn set_filter(&mut self, id: &str, on: bool) {
        if id == "uncaught" {
            self.uncaught = Some(on);
        } else {
            self.overrides.insert(id.to_owned(), on);
        }
    }

    /// Put the choices that changed from `base` to `mine` into these.
    pub fn merge(&mut self, base: &Self, mine: &Self) {
        if mine.raised != base.raised {
            self.raised = mine.raised;
            // As in `set_raised`: the switch covers every language's.
            self.overrides
                .retain(|id, _| !THROW_FILTER_IDS.contains(&id.as_str()));
        }
        if mine.uncaught != base.uncaught {
            self.uncaught = mine.uncaught;
        }
        for id in base.overrides.keys().chain(mine.overrides.keys()) {
            let on = mine.overrides.get(id);
            if on != base.overrides.get(id) {
                self.overrides.remove(id);
                self.overrides.extend(on.map(|on| (id.clone(), *on)));
            }
        }
    }

    /// Resolve once the adapter has listed the ids it understands. Keep
    /// existing order for active filters and append newly enabled ids in
    /// adapter order. An override from another debugger cannot leak through.
    pub fn resolve(&self, offered: &[(String, bool)], current: &[String]) -> Vec<String> {
        let raised = raised_filter_ids(offered).unwrap_or_default();
        let mut enabled = Vec::new();
        for id in current.iter().chain(offered.iter().map(|(id, _)| id)) {
            let Some((_, default)) = offered.iter().find(|(name, _)| name == id) else {
                continue;
            };
            let policy = if id == "uncaught" {
                self.uncaught
            } else if raised.contains(id) {
                self.raised
            } else {
                None
            };
            if self
                .overrides
                .get(id)
                .copied()
                .or(policy)
                .unwrap_or_else(|| *default || current.contains(id))
                && !enabled.contains(id)
            {
                enabled.push(id.clone());
            }
        }
        enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_takes_only_the_choices_that_changed() {
        let mut saved = ExceptionPrefs::default();
        saved.set_filter("uncaught", false);
        saved.set_filter("cpp_throw", true);
        saved.set_filter("userUnhandled", true);
        let mut mine = ExceptionPrefs::default();
        mine.set_filter("other", true);
        let mut both = saved.clone();
        both.merge(&ExceptionPrefs::default(), &mine);
        assert_eq!(both.uncaught, Some(false));
        assert_eq!(both.overrides.len(), 3);

        let mut mine = both.clone();
        mine.set_raised(true);
        mine.overrides.remove("other");
        saved.set_filter("objc_throw", true);
        saved.merge(&both, &mine);
        assert_eq!(saved.raised, Some(true));
        assert_eq!(
            saved.overrides.keys().collect::<Vec<_>>(),
            ["userUnhandled"]
        );
    }
}
