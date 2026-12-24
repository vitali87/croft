//! Shared data types for the Test Runner: the per-test status and case record
//! the parser produces and the worker streams to the app.

/// What the worker is currently doing, surfaced as the panel's busy state.
/// `Discovering` lists tests without running them (`cargo test -- --list`);
/// `Running` executes them. Both compile the test binary first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Discovering,
    Running,
}

/// Lifecycle of one test, mirroring VS Code's test states. `NotRun` is the
/// discovered-but-unexecuted state; `Running` is set while a run is in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestStatus {
    NotRun,
    Running,
    Passed,
    Failed,
    Skipped,
}

/// One test case keyed by its full path as the runner prints it (for cargo
/// `module::submodule::name`, for pytest the node ID
/// `tests/test_x.py::TestGroup::test_y` — both use `::`). The suite grouping in
/// the panel is derived from this path, so the parser need not know about the
/// tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCase {
    pub name: String,
    pub status: TestStatus,
}

/// Split a test's full name into `(suite, leaf)` at the last `::` outside any
/// pytest `[...]` parametrize suffix. Pytest parameter values often contain
/// `::` (`test_parse_sku[food::12]`, `test_ipv6[::1]`), so a bare `rsplit`
/// would turn part of the parameter into a fake suite (#1070).
pub fn split_suite_and_leaf(full_name: &str) -> (Option<&str>, &str) {
    let search_end = if let Some(py_idx) = full_name.find(".py::") {
        let test_start = py_idx + ".py::".len();
        full_name[test_start..]
            .find('[')
            .map_or(full_name.len(), |open| test_start + open)
    } else {
        full_name.len()
    };
    match full_name[..search_end].rfind("::") {
        Some(idx) => (Some(&full_name[..idx]), &full_name[idx + 2..]),
        None => (None, full_name),
    }
}

impl TestCase {
    /// Split `module::submodule::name` into (suite, leaf): everything before the
    /// last `::` (outside any pytest `[...]` parametrize suffix) is the suite,
    /// and the rest is the leaf. A path with no `::` (a crate-root test) has no
    /// suite.
    pub fn suite_and_leaf(&self) -> (Option<&str>, &str) {
        split_suite_and_leaf(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pytest_parametrize_colons_stay_in_the_leaf() {
        assert_eq!(
            split_suite_and_leaf("tests/unit/test_pricing.py::test_parse_sku[food::12]"),
            (
                Some("tests/unit/test_pricing.py"),
                "test_parse_sku[food::12]"
            )
        );
        assert_eq!(
            split_suite_and_leaf("tests/unit/test_pricing.py::TestC::test_y[a::b-c]"),
            (Some("tests/unit/test_pricing.py::TestC"), "test_y[a::b-c]")
        );
        assert_eq!(
            split_suite_and_leaf("tests/[unit]/test_pricing.py::test_ipv6[::1]"),
            (Some("tests/[unit]/test_pricing.py"), "test_ipv6[::1]")
        );
        assert_eq!(
            split_suite_and_leaf("crate_mod::sub::rust_test"),
            (Some("crate_mod::sub"), "rust_test")
        );
        assert_eq!(split_suite_and_leaf("bare_test"), (None, "bare_test"));
    }
}
