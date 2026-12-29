//! The Testing sidebar view: a tree of test suites and cases with live pass/
//! fail status, mirroring VS Code's Testing view. Results stream in from the
//! test worker ([`crate::testing::worker`]); the panel projects them
//! into a suite tree (grouped by the module path) and exposes the failing-test
//! count that drives the beaker activity-icon badge. A run is kicked off from
//! the Command Palette ("Testing: Run All Tests") or the panel's Enter key.

use crate::widgets::view_cx::ViewCx;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::Widget,
};

use crate::testing::model::{Activity, TestCase, TestStatus};
use crate::testing::worker::{CoverageError, ResultSink};
use crate::theme::Theme;
use crate::widgets::scrollbar;

const FOCUS_BORDER_RGB: (u8, u8, u8) = (0x4e, 0x9a, 0xff);
const COLOR_HEADER: Color = Color::Rgb(0xE8, 0xEE, 0xF8);
const COLOR_DIM: Color = Color::Rgb(0x60, 0x68, 0x78);
const COLOR_CASE: Color = Color::Rgb(0xCC, 0xCC, 0xCC);

/// Codicon status glyphs (Nerd Fonts preserve codicon codepoints): `check`
/// (U+EAB2) for a pass, `error` (U+EA87) for a fail, `circle-filled` (U+EA71)
/// for the running / skipped dot, `play` (U+EB2C) for a not-yet-run case and
/// the suite headers — the glyph doubles as the click-to-run button, so the
/// idle state advertises it. Verified against the glyphs already used in
/// `crate::widgets::problems` and `crate::icons`.
const GLYPH_PASS: char = '\u{eab2}';
const GLYPH_FAIL: char = '\u{ea87}';
const GLYPH_DOT: char = '\u{ea71}';
const GLYPH_PLAY: char = '\u{eb2c}';

/// A rendered line, used to map a click row back to a case or suite header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderRow {
    Header(usize),
    Case(usize),
}

/// What a click in the tree resolves to (see [`TestingPanel::hit_at`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowHit {
    /// The play glyph of a test case: run it.
    RunCase(String),
    /// A test case's name: reveal its source in the editor.
    ShowCase(String),
    /// The play glyph of a suite header: run the whole suite.
    RunSuite(String),
    /// A row's eye glyph: watch that test or suite, or stop (#263).
    ToggleWatch(crate::testing::watch::WatchScope),
    /// A case's coverage glyph: run that test with coverage (#263).
    CoverCase(String),
    /// A suite header's coverage glyph: run the suite with coverage.
    CoverSuite(String),
}

/// The watch toggle's glyph (codicon `eye`).
const GLYPH_WATCH: char = '\u{ea70}';

/// The run-with-coverage glyph (codicon `graph`, a bar chart).
const GLYPH_COVERAGE: char = '\u{eb03}';

pub struct TestingPanel {
    /// All known cases, kept sorted by name; status is updated in place as
    /// result lines stream in.
    cases: Vec<TestCase>,
    activity: Activity,
    /// `Some(ok)` after a run completes (`ok` = the runner exited 0); `None`
    /// before the first run. Surfaces a failed run that reported no Failed
    /// case (compile error, zero matching tests) in the summary line.
    last_run_ok: Option<bool>,
    /// Whether the last run streamed at least one Failed case. Distinguishes
    /// a real reported failure from a run that died unreported while an OLD
    /// Failed case still sits in the tree — the "run failed" marker keys on
    /// this, not on the (possibly stale) failed tally.
    run_reported_failed: bool,
    /// A run just ended red; consumed once by the app (#358), so a failing
    /// run notifies once, not once per test.
    failed_run: bool,
    /// The last discovery's lister exited nonzero (a collection error, a
    /// build failure), which an empty tree alone cannot tell from a project
    /// with no tests (#845). Cleared when anything starts again.
    discovery_failed: bool,
    /// The summary's "see OUTPUT › Test Runner" pointer, as last drawn:
    /// clicking it opens the runner's output. Empty when not shown.
    pub last_output_hint: Rect,
    /// What the run in flight (or the last one) reported: passed, failed,
    /// skipped. Reset when a run starts, so it describes that run alone,
    /// never the older results still in the tree (#856).
    run_tally: (usize, usize, usize),
    /// The first failing test (in tree order) this run reported, reset
    /// with `run_tally`, so an older failure still in the tree is never
    /// named as this run's (#1547).
    run_first_failed: Option<String>,
    /// The last coverage run's report (#263).
    pub coverage: Option<crate::testing::coverage::Coverage>,
    coverage_error: Option<CoverageError>,
    coverage_fresh: bool,
    /// A run or discovery just ended, with its `ok`; consumed once by the
    /// app to judge a watched rerun (#263).
    finished: Option<Option<bool>>,
    /// Watch mode (#263): what reruns on save.
    pub watch: crate::testing::watch::TestWatch,
    /// The header's watch-all toggle, as last drawn.
    pub last_watch_all: Rect,
    /// The TESTING header's run-all-with-coverage glyph (#263).
    pub last_cover_all: Rect,
    /// Latest cargo build-status line while busy (e.g. "Compiling ratatui"), so
    /// a long compile shows movement instead of a static "Discovering tests".
    progress: Option<String>,
    /// Latched by [`Self::on_refused`] and consumed by the app's drain, which
    /// surfaces the no-runner status message.
    refused: bool,
    /// The last discovery or run found no enabled test runner for this
    /// workspace (#955), so an empty panel explains why instead of showing
    /// "Run All Tests (Enter)".
    no_runner: bool,
    /// Latched by [`Self::on_cancelled`] for the app's "Test run cancelled".
    cancelled: bool,
    /// Latched by [`Self::on_stopped`] for the app to say the run stopped.
    stopped: bool,
    /// The summary line's Stop control while a run is in flight (#1534).
    pub last_stop: Rect,
    /// Pre-run statuses of the cases the last `start_single`/`start_filter`
    /// marked Running (`None` = the start inserted the case). A worker
    /// refusal restores the tree from this snapshot exactly — old
    /// Passed/Failed/Skipped results come back instead of demoting to
    /// NotRun. Cleared when the run actually starts answering.
    prerun: Vec<(String, Option<TestStatus>)>,
    /// A single-test or filtered run is in flight (#1371): the rest of the
    /// tree keeps its results, whatever the runner says about it.
    scoped: bool,
    /// The name filter of a scoped filtered run (`None` for a single-test
    /// run): a skip for a row the panel has not seen yet counts only when
    /// the filter selects it, since jest/vitest report every test the filter
    /// left out as skipped too.
    scope_filter: Option<String>,
    scroll: usize,

    pub last_area: Rect,
    pub last_scrollbar: Rect,
    rows: Vec<RenderRow>,
    first_row_y: u16,
    viewport_rows: u16,
    /// Details for failed cases only, retained across unrelated scoped runs.
    failures: std::collections::HashMap<String, crate::testing::failure_site::Failure>,
    /// Package/target prefixes and their absolute crate roots from Cargo.
    cargo_targets: std::collections::BTreeMap<String, std::path::PathBuf>,
}

impl TestingPanel {
    pub fn new() -> Self {
        Self {
            cases: Vec::new(),
            activity: Activity::Idle,
            last_run_ok: None,
            run_reported_failed: false,
            failed_run: false,
            discovery_failed: false,
            last_output_hint: Rect::default(),
            run_tally: (0, 0, 0),
            run_first_failed: None,

            scoped: false,
            scope_filter: None,
            coverage: None,
            coverage_error: None,
            coverage_fresh: false,
            finished: None,
            watch: crate::testing::watch::TestWatch::default(),
            last_watch_all: Rect::default(),
            last_cover_all: Rect::default(),
            progress: None,
            refused: false,
            no_runner: false,
            cancelled: false,
            stopped: false,
            last_stop: Rect::default(),
            prerun: Vec::new(),
            scroll: 0,
            last_area: Rect::default(),
            last_scrollbar: Rect::default(),
            rows: Vec::new(),
            first_row_y: 0,
            viewport_rows: 0,
            failures: std::collections::HashMap::new(),
            cargo_targets: Default::default(),
        }
    }

    /// A run or discovery is starting: clear stale results (the test binary
    /// recompiles and re-emits the full set) and show the busy state until the
    /// first case lands.
    pub fn on_busy_started(&mut self, activity: Activity) {
        self.cases.clear();
        self.prerun.clear();
        self.scoped = false;
        self.scope_filter = None;
        self.activity = activity;
        self.last_run_ok = None;
        self.run_reported_failed = false;
        self.failed_run = false;
        self.discovery_failed = false;
        self.run_tally = (0, 0, 0);
        self.run_first_failed = None;
        self.progress = None;
        self.no_runner = false;
        self.scroll = 0;
        self.failures.clear();
        self.cargo_targets.clear();
    }

    /// Forget everything (workspace re-root): the new project's tests are
    /// unrelated, so the tree, tally, busy state, and scroll all start over.
    /// Leaving the old tree in place would also block `open_testing_view`'s
    /// discover-on-empty, so the new project would never be discovered.
    pub fn reset(&mut self) {
        self.cases.clear();
        self.activity = Activity::Idle;
        self.last_run_ok = None;
        self.run_reported_failed = false;
        self.failed_run = false;
        self.discovery_failed = false;
        self.run_tally = (0, 0, 0);
        self.run_first_failed = None;
        self.progress = None;
        // The refusal latch and rollback snapshot belong to the old
        // workspace; carrying either across a re-root would surface a stale
        // no-runner status or restore cases into the new project's tree.
        self.refused = false;
        self.no_runner = false;
        self.prerun.clear();
        self.scoped = false;
        self.scope_filter = None;
        self.scroll = 0;
        self.finished = None;
        // The watched names described the old project.
        self.watch.clear();
        self.failures.clear();
        self.cargo_targets.clear();
    }

    pub fn record_cargo_target(&mut self, target: String, source: std::path::PathBuf) {
        self.cargo_targets.insert(target, source);
    }

    pub fn cargo_source(&self, name: &str) -> Option<&std::path::Path> {
        self.cargo_targets
            .get(name.split_once("::")?.0)
            .map(|s| s.as_path())
    }

    /// A crate root always wins over a sibling in the same directory.
    /// Only infer a submodule's target when its directory is unambiguous.
    pub fn cargo_target_for(&self, file: &std::path::Path) -> Option<&str> {
        let mut best = None;
        let mut depth = 0;
        for (key, source) in &self.cargo_targets {
            if file == source {
                return Some(key);
            }
            if let Some(dir) = source.parent()
                && file.starts_with(dir)
            {
                let n = dir.components().count();
                if n > depth {
                    best = Some(key.as_str());
                    depth = n;
                } else if n == depth {
                    best = None;
                }
            }
        }
        best
    }

    pub fn case_at_file(&self, leaf: &str, file: Option<&std::path::Path>) -> Option<String> {
        let Some(target) = file.and_then(|file| self.cargo_target_for(file)) else {
            return self.sole_case_with_leaf(leaf);
        };
        let mut matching = self.cases.iter().filter(|c| {
            c.name.split_once("::").is_some_and(|(t, _)| t == target)
                && c.suite_and_leaf().1 == leaf
        });
        let first = matching.next()?;
        matching.next().is_none().then(|| first.name.clone())
    }

    pub fn set_failure(&mut self, name: String, failure: crate::testing::failure_site::Failure) {
        self.failures.insert(name, failure);
    }

    pub fn failure(&self, name: &str) -> Option<&crate::testing::failure_site::Failure> {
        let i = self
            .cases
            .binary_search_by(|c| c.name.as_str().cmp(name))
            .ok()?;
        if self.cases[i].status != TestStatus::Failed {
            return None;
        }
        self.failures.get(name)
    }

    pub fn failure_reason(&self, name: &str) -> Option<&str> {
        self.failure(name).map(|f| f.reason.as_str())
    }

    /// Update the live compile-progress line shown while busy.
    pub fn set_progress(&mut self, line: String) {
        self.progress = Some(line);
    }

    /// Begin a single-test run: mark that case Running and enter the busy state
    /// WITHOUT clearing the tree (unlike a full run/discovery, which re-emits
    /// every case). The worker streams the result back to update it in place.
    pub fn start_single(&mut self, name: &str) {
        self.activity = Activity::Running;
        self.progress = None;
        self.run_reported_failed = false;
        self.failed_run = false;
        self.discovery_failed = false;
        self.run_tally = (0, 0, 0);
        self.run_first_failed = None;
        // Snapshot the pre-run status (None = about to be inserted) so a
        // worker refusal can put the tree back exactly.
        let old = self.cases.iter().find(|c| c.name == name).map(|c| c.status);
        self.prerun = vec![(name.to_string(), old)];
        self.scoped = true;
        self.scope_filter = None;
        self.apply_case(TestCase {
            name: name.to_string(),
            status: TestStatus::Running,
        });
    }

    /// Begin a run of these exact cases (#1535: Rerun Failed Tests): mark
    /// each Running, as [`Self::start_single`] marks one, keeping the rest
    /// of the tree.
    pub fn start_many(&mut self, names: &[String]) {
        self.activity = Activity::Running;
        self.progress = None;
        self.run_reported_failed = false;
        self.failed_run = false;
        self.discovery_failed = false;
        self.run_tally = (0, 0, 0);
        self.run_first_failed = None;
        self.prerun = Vec::new();
        for c in &mut self.cases {
            if names.contains(&c.name) {
                self.prerun.push((c.name.clone(), Some(c.status)));
                c.status = TestStatus::Running;
            }
        }
    }

    /// Begin a filtered run (a suite, or a run-at-cursor by leaf name): mark
    /// every known case whose name contains `pattern` as Running and enter the
    /// busy state, keeping the rest of the tree. cargo's name filter is a
    /// substring match, so the same `pattern` selects the same set.
    pub fn start_filter(&mut self, pattern: &str) {
        self.activity = Activity::Running;
        self.progress = None;
        self.run_reported_failed = false;
        self.failed_run = false;
        self.discovery_failed = false;
        self.run_tally = (0, 0, 0);
        self.run_first_failed = None;
        // Snapshot each selected case's pre-run status for a refusal rollback.
        self.prerun = Vec::new();
        self.scoped = true;
        self.scope_filter = Some(pattern.to_string());
        for c in &mut self.cases {
            if case_matches_filter(&c.name, pattern) {
                self.prerun.push((c.name.clone(), Some(c.status)));
                c.status = TestStatus::Running;
            }
        }
    }

    /// Apply one streamed result: update the matching case in place, or insert
    /// it (kept sorted by name so the tree is stable).
    pub fn apply_case(&mut self, case: TestCase) {
        // vitest and jest run one test, or a suite, as the whole file under
        // a `-t` filter and report every test it left out as skipped (`#
        // SKIP`, `pending`). That is the filter, not a result (#1371): in a
        // scoped run a skip lands only on a row the run marked Running, so
        // the rest of the file keeps its last pass or failure, and the tally.
        // A skip for a name the panel has not seen (discovery listed only the
        // files) counts only when the run's filter selects it.
        if self.scoped && case.status == TestStatus::Skipped {
            let keep = match self.cases.iter().find(|c| c.name == case.name) {
                Some(c) => c.status == TestStatus::Running,
                None => self
                    .scope_filter
                    .as_deref()
                    .is_some_and(|f| case_matches_filter(&case.name, f)),
            };
            if !keep {
                return;
            }
        }
        if case.status == TestStatus::Failed {
            self.run_reported_failed = true;
            if self
                .run_first_failed
                .as_ref()
                .is_none_or(|first| case.name < *first)
            {
                self.run_first_failed = Some(case.name.clone());
            }
        }
        let (passed, failed, skipped) = &mut self.run_tally;
        match case.status {
            TestStatus::Passed => *passed += 1,
            TestStatus::Failed => *failed += 1,
            TestStatus::Skipped => *skipped += 1,
            TestStatus::NotRun | TestStatus::Running => {}
        }
        match self.cases.binary_search_by(|c| c.name.cmp(&case.name)) {
            Ok(i) => {
                // A failure reported by THIS run is never downgraded. Two test
                // harnesses in one `cargo test --no-fail-fast` (an ordinary
                // workspace) can report the same test path, and stdout carries
                // no harness identity to tell them apart — cargo's "Running
                // unittests …" banner is on stderr, a separate stream read by a
                // separate thread, so no reliable ordering exists between them.
                // This row therefore stands for every test with that name, and
                // is only honest if it shows the worst outcome: a pass landing
                // second used to erase a real failure, leaving a green tally
                // and no badge. Scoped to a run — the run-start paths clear the
                // tree or mark the case Running first, so a Failed sitting here
                // came from the run in progress.
                // `Running` is exempt: it is not a result but the run-start
                // mark, which `start_single` paints through this same call.
                // Blocking it froze a fixed test on its old red row, hid the
                // fact that a run had started, and then discarded the pass.
                let already_failed_in_run = self.activity == Activity::Running
                    && self.cases[i].status == TestStatus::Failed;
                let downgrade = already_failed_in_run
                    && !matches!(case.status, TestStatus::Failed | TestStatus::Running);
                if !downgrade {
                    if case.status != TestStatus::Running && !already_failed_in_run {
                        self.failures.remove(&case.name);
                    }
                    self.cases[i].status = case.status;
                }
            }
            Err(i) => {
                if case.status != TestStatus::Running {
                    self.failures.remove(&case.name);
                }
                self.cases.insert(i, case);
            }
        }
    }

    /// A run or discovery finished. `ok` is the runner's exit success. For a
    /// run it is the verdict; for a discovery it only says whether the
    /// listing worked (#845), so it marks a failed discovery and never
    /// becomes a run's pass or fail (the app still sees `None` for it). A
    /// marked case the run never reported (compile error, a test renamed
    /// since discovery) is rolled back like a refusal — its old result
    /// returns, a start-inserted case disappears — instead of spinning its
    /// Running dot forever.
    pub fn on_finished(&mut self, ok: Option<bool>) {
        let discovery = self.activity == Activity::Discovering;
        let single_run = self.scoped && self.scope_filter.is_none() && self.prerun.len() == 1;
        self.scoped = false;
        self.scope_filter = None;
        self.activity = Activity::Idle;
        self.progress = None;
        if discovery {
            self.discovery_failed = ok == Some(false);
            self.finished = Some(None);
            return;
        }
        for (name, old) in std::mem::take(&mut self.prerun) {
            let Some(i) = self.cases.iter().position(|c| c.name == name) else {
                continue;
            };
            if self.cases[i].status != TestStatus::Running {
                continue; // it reported: keep the fresh result
            }
            match old {
                // Clean exit from a single-test run with no result for the
                // requested case means the filter matched nothing: clear its
                // stale prior status to NotRun instead of leaving a fixed or
                // renamed test stuck red/green (#1383).
                Some(_) if ok == Some(true) && single_run => {
                    self.cases[i].status = TestStatus::NotRun;
                }
                Some(status) => self.cases[i].status = status,
                None => {
                    self.cases.remove(i);
                }
            }
        }
        if ok.is_some() {
            self.last_run_ok = ok;
        }
        if ok == Some(false) {
            self.failed_run = true;
        }
        self.finished = Some(ok);
    }

    /// Consume the run-ended latch: `Some(ok)` once per finished run.
    pub fn take_finished(&mut self) -> Option<Option<bool>> {
        self.finished.take()
    }

    /// The first failing case: prefers a failure from the run that just
    /// finished (if still failed), then a failure inside the active watch
    /// scope, then the first failing case in tree order (#1073).
    pub fn first_failed(&self) -> Option<String> {
        if let Some(name) = self.run_first_failed.as_deref()
            && self
                .cases
                .iter()
                .any(|c| c.name == name && c.status == TestStatus::Failed)
        {
            return Some(name.to_string());
        }
        if let Some(scope) = self.watch.scope() {
            if let Some(c) = self
                .cases
                .iter()
                .find(|c| c.status == TestStatus::Failed && case_in_watch_scope(c, scope))
            {
                return Some(c.name.clone());
            }
            // When the watched run itself failed without reporting any case in
            // scope (e.g. a syntax or import error), do not fall back to an
            // unrelated stale failure outside the watch scope (#1073). Key on
            // the persistent `last_run_ok` / `run_reported_failed` state rather
            // than the one-shot `failed_run` notification latch, which the tick
            // consumes right after `tick_test_watch`.
            if self.last_run_ok == Some(false) && !self.run_reported_failed {
                return None;
            }
        }
        self.cases
            .iter()
            .find(|c| c.status == TestStatus::Failed)
            .map(|c| c.name.clone())
    }

    /// The first failing case within the active watch scope (preferring a
    /// failure produced by the run that just finished), so a watched notice
    /// never blames an unrelated stale failure elsewhere in the tree (#1073).
    pub fn first_failed_in_watch(&self) -> Option<String> {
        let Some(scope) = self.watch.scope() else {
            return self.first_failed();
        };
        if let Some(name) = self.run_first_failed.as_deref()
            && self.cases.iter().any(|c| {
                c.name == name && c.status == TestStatus::Failed && case_in_watch_scope(c, scope)
            })
        {
            return Some(name.to_string());
        }
        self.cases
            .iter()
            .find(|c| c.status == TestStatus::Failed && case_in_watch_scope(c, scope))
            .map(|c| c.name.clone())
    }

    /// The column of the rows' watch glyph: the last one before the
    /// scrollbar lane. Render and hit-test both use it.
    fn watch_col(&self) -> u16 {
        self.last_area.x + self.last_area.width.saturating_sub(3)
    }

    /// The run-with-coverage glyphs' column, just left of the eyes (#263).
    fn cover_col(&self) -> u16 {
        self.watch_col().saturating_sub(2)
    }

    /// Consume the failed-run latch (one notification per red run). Cleared
    /// wherever `run_reported_failed` is, so a red that was never consumed
    /// (a re-root, a new run) cannot fire against a different run's counts.
    pub fn take_failed_run(&mut self) -> bool {
        std::mem::take(&mut self.failed_run)
    }

    /// Whether the last run reported any case at all. False after a compile
    /// error or a runner that died, when the tally is meaningless.
    pub fn run_reported_failed(&self) -> bool {
        self.run_reported_failed
    }

    /// Whether the last discovery or run failed without the tree showing
    /// why: a listing that errored, or a run that exited nonzero with no
    /// Failed case (a build failure, a collection error, a runner that never
    /// started). The summary then points at the runner's own output (#845).
    pub fn failed_unexplained(&self) -> bool {
        self.activity == Activity::Idle
            && (self.discovery_failed
                || (self.last_run_ok == Some(false) && !self.run_reported_failed))
    }

    /// How the run that just ended went, as one status-bar line (#856):
    /// `label` names what ran, `ok` is the runner's exit success and `secs`
    /// how long the run took. One result reads `label passed (0.4 s)`,
    /// several `label: 1 failed, 2 passed (1.3 s)`. A run that failed with
    /// no failing test to show points at the runner's output instead.
    pub fn run_outcome(&self, label: &str, ok: bool, secs: f64) -> String {
        let (passed, failed, skipped) = self.run_tally;
        if !ok && failed == 0 {
            return String::from("Run failed — see OUTPUT › Test Runner");
        }
        let took = format!("({secs:.1} s)");
        match (passed, failed, skipped) {
            (0, 0, 0) => format!("{label}: no test ran {took}"),
            (1, 0, 0) => format!("{label} passed {took}"),
            (0, 1, 0) => format!("{label} failed {took}"),
            (0, 0, 1) => format!("{label} skipped {took}"),
            _ => {
                let counts: Vec<String> =
                    [(failed, "failed"), (passed, "passed"), (skipped, "skipped")]
                        .iter()
                        .filter(|(n, _)| *n > 0)
                        .map(|(n, what)| format!("{n} {what}"))
                        .collect();
                format!("{label}: {} {took}", counts.join(", "))
            }
        }
    }

    /// How the run that just ended went, for screen reader mode (#1547):
    /// the counts, then the first failing test by name, so the result is
    /// heard and not only shown. `ok` is the runner's exit success.
    pub fn spoken_outcome(&self, ok: bool) -> String {
        let (passed, failed, skipped) = self.run_tally;
        if !ok && failed == 0 {
            return String::from("Test run failed, see OUTPUT, Test Runner");
        }
        let counts: Vec<String> = [(failed, "failed"), (passed, "passed"), (skipped, "skipped")]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect();
        let mut out = if counts.is_empty() {
            String::from("Tests finished: no test ran")
        } else {
            format!("Tests finished: {}", counts.join(", "))
        };
        if let Some(name) = self.run_first_failure() {
            out.push_str(&format!(". First failure: {name}"));
        }
        out
    }

    /// The first failing test, when the run that just ended had a failure;
    /// a failure kept from an earlier run is not this run's news.
    pub fn run_first_failure(&self) -> Option<String> {
        self.run_first_failed.clone()
    }

    /// A coverage run's report arrived (#263): keep it for the explorer
    /// percentages, the gutter and the status bar, or keep why there is
    /// none for the app to offer the install.
    pub fn on_coverage(
        &mut self,
        result: Result<crate::testing::coverage::Coverage, CoverageError>,
    ) {
        match result {
            Ok(coverage) => {
                self.coverage = Some(coverage);
                self.coverage_error = None;
                self.coverage_fresh = true;
            }
            Err(e) => self.coverage_error = Some(e),
        }
    }

    /// Consume the "a new coverage report arrived" latch.
    pub fn take_coverage_fresh(&mut self) -> bool {
        std::mem::take(&mut self.coverage_fresh)
    }

    /// Consume why the last coverage run produced nothing.
    pub fn take_coverage_error(&mut self) -> Option<CoverageError> {
        self.coverage_error.take()
    }

    /// The worker refused a queued request because no enabled runner claims
    /// the root anymore (disabled between the app's check and the queue
    /// drain). Restore the tree exactly as it was before the `start_*` call
    /// painted Running marks — old results come back, a start-inserted case
    /// is removed — and latch the refusal for the app to surface as a status.
    /// (A bare finish would have stranded the marks Running forever.)
    pub fn on_refused(&mut self) {
        self.activity = Activity::Idle;
        self.scoped = false;
        self.scope_filter = None;
        self.progress = None;
        for (name, old) in std::mem::take(&mut self.prerun) {
            match old {
                Some(status) => {
                    if let Some(c) = self.cases.iter_mut().find(|c| c.name == name) {
                        c.status = status;
                    }
                }
                None => self.cases.retain(|c| c.name != name),
            }
        }
        self.refused = true;
        self.no_runner = true;
    }

    /// Record that a quiet discovery found no enabled test runner for this
    /// workspace without triggering a status-bar refusal (#955). Returns
    /// whether the panel's empty-state presentation changed.
    pub fn on_no_runner(&mut self) -> bool {
        if !self.cases.is_empty() || self.no_runner {
            return false;
        }
        self.no_runner = true;
        true
    }

    /// Consume the refusal latch (one status message per refusal).
    pub fn take_refusal(&mut self) -> bool {
        std::mem::take(&mut self.refused)
    }

    /// A cancelled run or discovery ended (#1534). The cases a single or
    /// filtered start marked Running go back to what they were, like a
    /// refusal; any other case that never reported is not run. The run
    /// ends without a verdict.
    pub fn on_cancelled(&mut self) {
        let prev_no_runner = self.no_runner;
        self.on_refused();
        self.refused = false;
        self.no_runner = prev_no_runner;
        for c in &mut self.cases {
            if c.status == TestStatus::Running {
                c.status = TestStatus::NotRun;
            }
        }
        self.cancelled = true;
        self.finished = Some(None);
    }

    /// Consume the cancel latch (one status message per cancel).
    pub fn take_cancelled(&mut self) -> bool {
        std::mem::take(&mut self.cancelled)
    }

    /// The test runner's thread crashed with this run or discovery in
    /// flight (#2592): it ends as a cancelled one does, without a verdict,
    /// and the stop is latched for the app to say why.
    pub fn on_stopped(&mut self) {
        self.on_cancelled();
        self.cancelled = false;
        self.stopped = true;
    }

    /// Consume the stop latch (one status message per stop).
    pub fn take_stopped(&mut self) -> bool {
        std::mem::take(&mut self.stopped)
    }

    /// Whether a run or discovery is in flight (used to suppress overlapping
    /// kicks — the test binary compile is expensive, so never double-spawn).
    pub fn is_busy(&self) -> bool {
        self.activity != Activity::Idle
    }

    /// No tests known yet (never discovered or run). Drives the one-shot
    /// discover-on-open so re-opening a populated view doesn't recompile.
    pub fn is_empty(&self) -> bool {
        self.cases.is_empty()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn cases_for_test(&self) -> Vec<(String, TestStatus)> {
        self.cases
            .iter()
            .map(|c| (c.name.clone(), c.status))
            .collect()
    }

    /// The names of the tests the last run failed, in list order.
    pub fn failed_names(&self) -> Vec<String> {
        self.cases
            .iter()
            .filter(|c| c.status == TestStatus::Failed)
            .map(|c| c.name.clone())
            .collect()
    }

    /// Count of failing tests — the number the beaker badge shows.
    pub fn failed_count(&self) -> usize {
        self.cases
            .iter()
            .filter(|c| c.status == TestStatus::Failed)
            .count()
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let mut passed = 0;
        let mut failed = 0;
        let mut skipped = 0;
        for c in &self.cases {
            match c.status {
                TestStatus::Passed => passed += 1,
                TestStatus::Failed => failed += 1,
                TestStatus::Skipped => skipped += 1,
                _ => {}
            }
        }
        (passed, failed, skipped)
    }

    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = (self.scroll + n).min(self.max_scroll());
    }

    pub fn scroll_up(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    fn max_scroll(&self) -> usize {
        self.rows
            .len()
            .saturating_sub(self.viewport_rows.max(1) as usize)
    }

    /// Map a click/drag y within the scrollbar lane to a scroll offset. Returns
    /// true if the offset moved.
    pub fn scroll_to_bar_y(&mut self, y: u16) -> bool {
        let Some(metrics) = scrollbar::vertical_metrics(
            self.last_scrollbar,
            self.rows.len(),
            self.viewport_rows.max(1) as usize,
            self.scroll,
        ) else {
            return false;
        };
        let target = scrollbar::scroll_for_y(metrics, y);
        let moved = target != self.scroll;
        self.scroll = target;
        moved
    }

    /// What a click at `(x, y)` in the tree hits. The play/status glyph runs
    /// the case or suite; the case name shows (jumps to) its source — VS Code
    /// separates the two the same way: the label reveals, the play icon runs.
    /// A suite header's name is inert so a stray click never kicks a whole
    /// suite. The x thresholds mirror the render columns (glyphs at
    /// `inner.x + 1`/`+ 2`, names at `inner.x + 3`/`+ 4`).
    pub fn hit_at(&self, x: u16, y: u16) -> Option<RowHit> {
        if y < self.first_row_y || y >= self.first_row_y + self.viewport_rows {
            return None;
        }
        // `last_area` is the full bordered rect and the caller gates on it,
        // so both border columns reach here; they are pane chrome, not tree
        // — without this bound a left-border click satisfied the glyph
        // thresholds below and ran a whole suite.
        if x <= self.last_area.x || x + 1 >= self.last_area.x + self.last_area.width {
            return None;
        }
        let inner_x = self.last_area.x + 1;
        let shown = (y - self.first_row_y) as usize;
        let row = self.rows.get(self.scroll + shown)?;
        // A worker result can replace the model before a hover refresh
        // redraws these rows.
        let (RenderRow::Header(i) | RenderRow::Case(i)) = row;
        self.cases.get(*i)?;
        if x == self.cover_col() {
            return match row {
                RenderRow::Case(idx) => Some(RowHit::CoverCase(self.cases[*idx].name.clone())),
                RenderRow::Header(idx) => Some(RowHit::CoverSuite(
                    self.cases[*idx].suite_and_leaf().0?.to_string(),
                )),
            };
        }
        if x == self.watch_col() {
            use crate::testing::watch::WatchScope;
            return Some(RowHit::ToggleWatch(match row {
                RenderRow::Case(idx) => WatchScope::Test(self.cases[*idx].name.clone()),
                RenderRow::Header(idx) => {
                    WatchScope::Suite(self.cases[*idx].suite_and_leaf().0?.to_string())
                }
            }));
        }
        match row {
            RenderRow::Case(idx) => {
                let name = self.cases[*idx].name.clone();
                if x < inner_x + 4 {
                    Some(RowHit::RunCase(name))
                } else {
                    Some(RowHit::ShowCase(name))
                }
            }
            RenderRow::Header(idx) => {
                let suite = self.cases[*idx].suite_and_leaf().0?.to_string();
                (x < inner_x + 3).then_some(RowHit::RunSuite(suite))
            }
        }
    }

    /// A named case's current status, for tests that assert run marking.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn status_of(&self, name: &str) -> Option<TestStatus> {
        self.cases.iter().find(|c| c.name == name).map(|c| c.status)
    }

    /// The full name of the ONLY discovered case whose leaf matches, or
    /// `None` when the tree is empty, stale, or the leaf ambiguous — the
    /// caller then falls back to a substring run. Lets run-at-cursor target
    /// `parse::run` exactly instead of every test containing `run`.
    pub fn sole_case_with_leaf(&self, leaf: &str) -> Option<String> {
        let mut it = self.cases.iter().filter(|c| c.suite_and_leaf().1 == leaf);
        let first = it.next()?;
        it.next().is_none().then(|| first.name.clone())
    }

    /// Resolve a pytest test function `leaf` inside `rel_file` (with enclosing
    /// `classes`, outermost first) against discovered cases (#1071). Matches
    /// strictly by file identity (`case_file == rel_file`, or verified same
    /// physical file when `file_identity` is supplied) so a newly added file
    /// with a suffix-matching name never runs a different discovered file.
    /// Returns `(node_id, exact)`: `exact` is true for a single unparametrized
    /// case, false when parametrized cases matched (stripping `[...]` so pytest
    /// runs every parameter set of that function and nothing else). Returns
    /// `None` when no discovered case matches so the caller constructs the node
    /// ID directly from `rel_file` + `classes` + `leaf`.
    pub fn pytest_node_for_file_test(
        &self,
        rel_file: &str,
        classes: &[String],
        leaf: &str,
        file_identity: Option<(&std::path::Path, &std::path::Path)>,
    ) -> Option<(String, bool)> {
        let active_canon = file_identity.and_then(|(_, active)| active.canonicalize().ok());
        let test_root = file_identity.map(|(root, _)| root);
        let matched: Vec<(&str, &str)> = self
            .cases
            .iter()
            .filter_map(|c| {
                let (file_prefix, _) = c.name.split_once(".py::")?;
                let case_file = format!("{file_prefix}.py");
                let file_ok = case_file == rel_file
                    || match (test_root, active_canon.as_ref()) {
                        (Some(root), Some(canon)) => {
                            root.join(&case_file).canonicalize().ok().as_ref() == Some(canon)
                        }
                        _ => false,
                    };
                if !file_ok {
                    return None;
                }
                let (suite, case_leaf) = c.suite_and_leaf();
                let leaf_ok = case_leaf == leaf
                    || case_leaf
                        .strip_prefix(leaf)
                        .is_some_and(|tail| tail.starts_with('['));
                if !leaf_ok {
                    return None;
                }
                let case_classes: Vec<&str> = suite
                    .and_then(|s| s.split_once(".py::").map(|(_, cls)| cls))
                    .map(|cls| cls.split("::").collect())
                    .unwrap_or_default();
                let classes_ok = case_classes.len() == classes.len()
                    && case_classes
                        .iter()
                        .zip(classes.iter())
                        .all(|(a, b)| *a == b.as_str());
                classes_ok.then_some((c.name.as_str(), case_leaf))
            })
            .collect();
        let &(first_name, first_leaf) = matched.first()?;
        if matched.len() == 1 && first_leaf == leaf {
            return Some((first_name.to_string(), true));
        }
        // Parametrized (or multiple cases sharing this node): strip `[...]`
        // off the leaf to obtain the positional pytest node ID.
        let (suite, _) = crate::testing::model::split_suite_and_leaf(first_name);
        let node_id = match suite {
            Some(s) => format!("{s}::{leaf}"),
            None => first_name
                .split('[')
                .next()
                .unwrap_or(first_name)
                .to_string(),
        };
        Some((node_id, false))
    }

    /// Build the flat render-row list: one header per suite (in sorted
    /// order) followed by all of that suite's cases (#982). Grouping by suite
    /// rather than consecutive runs keeps a nested module (`tests::nested`)
    /// from splitting its parent suite (`tests`) into duplicate headers.
    fn build_rows(&mut self) {
        self.rows.clear();
        let mut suites = std::collections::BTreeMap::<_, Vec<usize>>::new();
        for (i, case) in self.cases.iter().enumerate() {
            suites.entry(case.suite_and_leaf().0).or_default().push(i);
        }
        for indices in suites.into_values() {
            self.rows.push(RenderRow::Header(indices[0]));
            self.rows.extend(indices.into_iter().map(RenderRow::Case));
        }
    }
}

/// Whether a discovered case name matches a filtered run's `pattern`. A
/// positional pytest node ID (`file.py::test_split`, `file.py::Cls::test_a`)
/// matches only that exact case, its parametrize variants (`[…]`), or its
/// nested members (`::`), never a sibling sharing a prefix (`test_split_rounding`,
/// #1071). Suite prefixes (`file.py::`) and other runners keep substring matching.
fn case_matches_filter(case_name: &str, pattern: &str) -> bool {
    if pattern.contains(".py::") && !pattern.ends_with("::") {
        case_name == pattern
            || case_name
                .strip_prefix(pattern)
                .is_some_and(|rest| rest.starts_with('[') || rest.starts_with("::"))
    } else {
        case_name.contains(pattern)
    }
}

fn case_in_watch_scope(case: &TestCase, scope: &crate::testing::watch::WatchScope) -> bool {
    use crate::testing::watch::WatchScope;
    match scope {
        WatchScope::All => true,
        WatchScope::Test(name) => case.name == *name,
        WatchScope::Suite(suite) => {
            case.suite_and_leaf().0 == Some(suite.as_str())
                || case.name.starts_with(&crate::testing::suite_pattern(suite))
        }
    }
}

fn status_glyph(status: TestStatus, theme: Theme) -> (char, Color) {
    match status {
        TestStatus::Passed => (GLYPH_PASS, theme.git_added()),
        TestStatus::Failed => (GLYPH_FAIL, theme.git_deleted()),
        TestStatus::Running => (GLYPH_DOT, theme.accent()),
        TestStatus::Skipped => (GLYPH_DOT, theme.ui(COLOR_DIM)),
        TestStatus::NotRun => (GLYPH_PLAY, theme.ui(COLOR_DIM)),
    }
}

impl ResultSink for TestingPanel {
    fn is_busy(&self) -> bool {
        TestingPanel::is_busy(self)
    }

    fn on_busy_started(&mut self, activity: Activity) {
        TestingPanel::on_busy_started(self, activity);
    }

    fn apply_case(&mut self, case: TestCase) {
        TestingPanel::apply_case(self, case);
    }

    fn record_cargo_target(&mut self, target: String, source: std::path::PathBuf) {
        TestingPanel::record_cargo_target(self, target, source);
    }

    fn set_failure(&mut self, name: String, failure: crate::testing::failure_site::Failure) {
        TestingPanel::set_failure(self, name, failure);
    }

    fn set_progress(&mut self, line: String) {
        TestingPanel::set_progress(self, line);
    }

    fn on_finished(&mut self, ok: Option<bool>) {
        TestingPanel::on_finished(self, ok);
    }

    fn on_refused(&mut self) {
        TestingPanel::on_refused(self);
    }

    fn on_no_runner(&mut self) -> bool {
        TestingPanel::on_no_runner(self)
    }

    fn on_cancelled(&mut self) {
        TestingPanel::on_cancelled(self);
    }

    fn on_stopped(&mut self) {
        TestingPanel::on_stopped(self);
    }

    fn on_coverage(&mut self, result: Result<crate::testing::coverage::Coverage, CoverageError>) {
        TestingPanel::on_coverage(self, result);
    }
}

impl Default for TestingPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl TestingPanel {
    /// Draw the view into `area` with this frame's [`ViewCx`].
    pub fn draw(&mut self, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
        let border_style = if cx.focused {
            Style::default().fg(Color::Rgb(
                FOCUS_BORDER_RGB.0,
                FOCUS_BORDER_RGB.1,
                FOCUS_BORDER_RGB.2,
            ))
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let block = crate::widgets::surface::view_block(cx.theme, true, border_style);
        let inner = block.inner(area);
        block.render(area, buf);
        crate::widgets::surface::paint_view_focus(
            buf,
            area,
            cx.theme,
            cx.focused,
            cx.theme.gradient(),
        );
        self.last_area = area;
        self.last_output_hint = Rect::default();
        self.last_stop = Rect::default();
        if inner.height == 0 || inner.width == 0 {
            return;
        }

        // Title.
        buf.set_stringn(
            inner.x + 1,
            inner.y,
            "TESTING",
            usize::from(inner.width - 1),
            Style::default()
                .fg(cx.theme.ui(COLOR_HEADER))
                .add_modifier(Modifier::BOLD),
        );

        // All content stops one column short of the border so the vertical
        // scrollbar (drawn at `right - 1`) has its own column and no string
        // bleeds past the panel into the neighbouring pane.
        let right = inner.x + inner.width;
        // Column budget up to the watch glyphs, which sit just left of the
        // scrollbar lane. `set_stringn` clips by DISPLAY width, so a
        // double-width (CJK) name stops at the budget instead of painting
        // twice it and bleeding through the border.
        let watch_col = self.watch_col();
        let cover_col = self.cover_col();
        let avail = |start_x: u16| watch_col.saturating_sub(start_x + 1) as usize;
        // Tree names stop short of the coverage glyphs too.
        let row_avail = |start_x: u16| cover_col.saturating_sub(start_x + 1) as usize;
        let dim = Style::default().fg(cx.theme.ui(COLOR_DIM));
        let theme = cx.theme;
        let eye = move |watched: bool| {
            let color = if watched {
                theme.accent()
            } else {
                theme.ui(COLOR_DIM)
            };
            (GLYPH_WATCH.to_string(), Style::default().fg(color))
        };
        {
            use crate::testing::watch::WatchScope;
            let (glyph, style) = eye(self.watch.is_watching(&WatchScope::All));
            buf.set_string(watch_col, inner.y, glyph, style);
            self.last_watch_all = Rect {
                x: watch_col,
                y: inner.y,
                width: 1,
                height: 1,
            };
            buf.set_string(cover_col, inner.y, GLYPH_COVERAGE.to_string(), dim);
            self.last_cover_all = Rect {
                x: cover_col,
                y: inner.y,
                width: 1,
                height: 1,
            };
        }

        // Summary line: busy state, the pass/fail/skip tally, or a kickoff hint.
        let (passed, failed, skipped) = self.counts();
        let summary_y = inner.y + 1;
        if self.activity != Activity::Idle {
            let label = match self.activity {
                Activity::Discovering => "Discovering tests",
                _ => "Running tests",
            };
            buf.set_stringn(
                inner.x + 1,
                summary_y,
                label,
                avail(inner.x + 1),
                Style::default().fg(cx.theme.accent()),
            );
            // The Stop control (#1534): a click, `s`, or Testing: Cancel
            // Test Run ends a run that hangs.
            let stop = "\u{25a0} Stop (s)";
            let stop_x = inner.x + 1 + label.chars().count() as u16 + 2;
            let room = avail(stop_x);
            if room >= stop.chars().count() {
                buf.set_string(
                    stop_x,
                    summary_y,
                    stop,
                    Style::default().fg(cx.theme.git_deleted()),
                );
                self.last_stop = Rect {
                    x: stop_x,
                    y: summary_y,
                    width: stop.chars().count() as u16,
                    height: 1,
                };
            }
        } else if self.cases.is_empty() {
            // A run or discovery that wiped the tree and then failed (compile
            // error on a full run, a collection error) must not hide behind
            // the kickoff hint.
            let (text, color) = if self.discovery_failed {
                ("Discovery failed", cx.theme.git_deleted())
            } else if self.last_run_ok == Some(false) {
                ("Run failed", cx.theme.git_deleted())
            } else if self.no_runner {
                ("No test runner detected", cx.theme.ui(COLOR_DIM))
            } else {
                ("Run All Tests (Enter)", cx.theme.ui(COLOR_DIM))
            };
            buf.set_stringn(
                inner.x + 1,
                summary_y,
                text,
                avail(inner.x + 1),
                Style::default().fg(color),
            );
        } else {
            // A nonzero runner exit with no Failed case in the tree (compile
            // error, a filter matching nothing) would otherwise keep the old
            // green tally: say so.
            let run_failed = self.last_run_ok == Some(false) && !self.run_reported_failed;
            // The marker leads so a narrow panel cannot clip it away.
            let mut tally = format!("{passed} passed · {failed} failed · {skipped} skipped");
            if let Some(pct) = self.coverage.as_ref().and_then(|c| c.percent()) {
                tally.push_str(&format!(" · {pct:.0}% covered"));
            }
            let summary = if self.discovery_failed {
                format!("discovery failed · {tally}")
            } else if run_failed {
                format!("run failed · {tally}")
            } else {
                tally
            };
            let color = if failed > 0 || run_failed || self.discovery_failed {
                cx.theme.git_deleted()
            } else {
                cx.theme.git_added()
            };
            buf.set_stringn(
                inner.x + 1,
                summary_y,
                &summary,
                avail(inner.x + 1),
                Style::default().fg(color),
            );
        }

        // Tree.
        self.build_rows();
        let mut body_y0 = inner.y + 2;
        let mut body_h = inner.height.saturating_sub(2);

        // A failure the tree cannot explain says where the reason is: the
        // runner's own output, a click (or `o`) away (#845). It takes the
        // row under the summary and the tree starts below it.
        if self.failed_unexplained() && body_h > 0 {
            let hint = "see OUTPUT › Test Runner";
            let room = avail(inner.x + 1);
            buf.set_stringn(
                inner.x + 1,
                body_y0,
                hint,
                room,
                Style::default().fg(cx.theme.accent()),
            );
            self.last_output_hint = Rect {
                x: inner.x + 1,
                y: body_y0,
                width: hint.chars().count().min(room) as u16,
                height: 1,
            };
            body_y0 += 1;
            body_h -= 1;
        }

        // While compiling the test binary the tree is empty; show the latest
        // cargo status line there so a multi-minute discovery visibly moves.
        if self.activity != Activity::Idle
            && self.cases.is_empty()
            && let Some(p) = &self.progress
            && body_h > 0
        {
            buf.set_stringn(
                inner.x + 1,
                body_y0,
                p,
                avail(inner.x + 1),
                Style::default().fg(cx.theme.ui(COLOR_DIM)),
            );
        } else if self.activity == Activity::Idle
            && self.cases.is_empty()
            && self.no_runner
            && !self.failed_unexplained()
            && body_h > 0
        {
            buf.set_stringn(
                inner.x + 1,
                body_y0,
                "Looked for Cargo.toml, go.mod, package.json, pytest.ini, conftest.py, test_*.py",
                avail(inner.x + 1),
                Style::default().fg(cx.theme.ui(COLOR_DIM)),
            );
        }
        self.first_row_y = body_y0;
        self.viewport_rows = body_h;
        if body_h == 0 {
            return;
        }
        self.scroll = self.scroll.min(self.max_scroll());

        for (shown, row) in self
            .rows
            .iter()
            .skip(self.scroll)
            .take(body_h as usize)
            .enumerate()
        {
            let y = body_y0 + shown as u16;
            match row {
                RenderRow::Header(case_idx) => {
                    let (suite, _) = self.cases[*case_idx].suite_and_leaf();
                    let suite = suite.unwrap_or("(root)");
                    // The suite's run button; its name (like a case's) is inert.
                    buf.set_string(
                        inner.x + 1,
                        y,
                        GLYPH_PLAY.to_string(),
                        Style::default().fg(cx.theme.ui(COLOR_DIM)),
                    );
                    // The suite's own file's coverage, right-aligned before
                    // its coverage glyph, when the last report has it.
                    let pct = self
                        .coverage
                        .as_ref()
                        .and_then(|c| c.suite_percent(suite))
                        .map(|p| format!("{p:.0}%"));
                    let pct_w = pct.as_ref().map_or(0, |p| p.len() as u16 + 1);
                    let name_room = row_avail(inner.x + 3).saturating_sub(pct_w as usize);
                    buf.set_stringn(
                        inner.x + 3,
                        y,
                        suite,
                        name_room,
                        Style::default()
                            .fg(cx.theme.ui(COLOR_HEADER))
                            .add_modifier(Modifier::BOLD),
                    );
                    if let Some(pct) = pct
                        && cover_col >= inner.x + 3 + pct_w
                    {
                        buf.set_string(cover_col - pct_w, y, &pct, dim);
                    }
                    buf.set_string(cover_col, y, GLYPH_COVERAGE.to_string(), dim);
                    let scope = crate::testing::watch::WatchScope::Suite(suite.to_string());
                    let (glyph, style) = eye(self.watch.is_watching(&scope));
                    buf.set_string(watch_col, y, glyph, style);
                }
                RenderRow::Case(case_idx) => {
                    let case = &self.cases[*case_idx];
                    let (_, leaf) = case.suite_and_leaf();
                    let (glyph, color) = status_glyph(case.status, cx.theme);
                    buf.set_string(
                        inner.x + 2,
                        y,
                        glyph.to_string(),
                        Style::default().fg(color),
                    );
                    let name_budget = row_avail(inner.x + 4);
                    buf.set_stringn(
                        inner.x + 4,
                        y,
                        leaf,
                        name_budget,
                        Style::default().fg(cx.theme.ui(COLOR_CASE)),
                    );
                    if case.status == TestStatus::Failed
                        && let Some(reason) = self.failure_reason(&case.name)
                    {
                        let leaf_w = unicode_width::UnicodeWidthStr::width(leaf);
                        if leaf_w + 4 < name_budget {
                            let suffix = format!(" — {reason}");
                            buf.set_stringn(
                                inner.x + 4 + leaf_w as u16,
                                y,
                                &suffix,
                                name_budget - leaf_w,
                                Style::default().fg(cx.theme.git_deleted()),
                            );
                        }
                    }
                    buf.set_string(cover_col, y, GLYPH_COVERAGE.to_string(), dim);
                    let scope = crate::testing::watch::WatchScope::Test(case.name.clone());
                    let (glyph, style) = eye(self.watch.is_watching(&scope));
                    buf.set_string(watch_col, y, glyph, style);
                }
            }
        }

        let lane = Rect {
            x: right.saturating_sub(1),
            y: body_y0,
            width: 1,
            height: body_h,
        };
        if let Some(metrics) =
            scrollbar::vertical_metrics(lane, self.rows.len(), body_h as usize, self.scroll)
        {
            self.last_scrollbar = lane;
            scrollbar::render_vertical(buf, metrics, cx.focused, cx.theme);
        } else {
            self.last_scrollbar = Rect::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(name: &str, status: TestStatus) -> TestCase {
        TestCase {
            name: name.into(),
            status,
        }
    }

    /// A tree after Run All: `add::one` and `add::two` passed, `sub::x` failed.
    fn ran_file() -> TestingPanel {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Passed),
            ("m.test.js::sub::x", TestStatus::Failed),
        ] {
            p.apply_case(case(name, status));
        }
        p.on_finished(Some(false));
        p
    }

    fn statuses(p: &TestingPanel) -> Vec<(&str, TestStatus)> {
        p.cases
            .iter()
            .map(|c| (c.name.as_str(), c.status))
            .collect()
    }

    fn row_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (0..area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// Applying results updates cases in place, refuses to downgrade a same-run failure across duplicate harness names, and lets reruns or discovery clear failures.
    #[test]
    fn apply_case_updates_in_place_and_preserves_failures() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for (name, status) in [
            ("m::a", TestStatus::Passed),
            ("m::b", TestStatus::Failed),
            ("m::c", TestStatus::Failed),
        ] {
            p.apply_case(case(name, status));
        }
        assert_eq!(p.failed_count(), 2);
        // Re-applying a name updates in place rather than duplicating.
        p.apply_case(case("m::d", TestStatus::Running));
        assert_eq!(p.cases.len(), 4);
        p.apply_case(case("m::d", TestStatus::Passed));
        assert_eq!(p.failed_count(), 2);
        assert_eq!(p.cases.len(), 4);

        // Duplicate name from a second harness in the same run cannot erase a failure.
        let mut dup = TestingPanel::new();
        dup.on_busy_started(Activity::Running);
        dup.apply_case(case("tests::works", TestStatus::Failed));
        dup.apply_case(case("tests::works", TestStatus::Passed));
        assert_eq!(dup.cases.len(), 1);
        assert_eq!(dup.failed_count(), 1);
        dup.on_finished(Some(false));

        // Re-running a failed test sets Running and allows a pass to turn it green.
        dup.start_single("tests::works");
        assert_eq!(dup.cases[0].status, TestStatus::Running);
        dup.apply_case(case("tests::works", TestStatus::Passed));
        dup.on_finished(Some(true));
        assert_eq!(dup.failed_count(), 0);

        // Discovery clears a previous run's failure.
        dup.on_busy_started(Activity::Running);
        dup.apply_case(case("tests::works", TestStatus::Failed));
        dup.on_finished(Some(false));
        dup.on_busy_started(Activity::Discovering);
        dup.apply_case(case("tests::works", TestStatus::NotRun));
        assert_eq!(dup.failed_count(), 0);
    }

    /// Scoped single-test and filtered runs keep untouched tree rows and drop runner-emitted skips outside their scope (#1371).
    #[test]
    fn scoped_runs_preserve_tree_and_filter_runner_skips() {
        // Single-test run marks only the target Running, preserves the tree, and drops out-of-scope skips.
        let mut p = ran_file();
        p.start_single("m.test.js::add::one");
        assert!(p.is_busy());
        assert_eq!(p.cases.len(), 3);
        assert_eq!(
            p.status_of("m.test.js::add::one"),
            Some(TestStatus::Running)
        );
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Skipped),
            ("m.test.js::sub::x", TestStatus::Skipped),
            ("m.test.js::new::later", TestStatus::Skipped),
        ] {
            p.apply_case(case(name, status));
        }
        p.on_finished(Some(true));
        assert_eq!(
            statuses(&p),
            [
                ("m.test.js::add::one", TestStatus::Passed),
                ("m.test.js::add::two", TestStatus::Passed),
                ("m.test.js::sub::x", TestStatus::Failed),
            ]
        );
        assert_eq!(p.counts(), (2, 1, 0), "header tally is unchanged");

        // Suite filter marks the suite Running, keeps skips inside it, and preserves other suites.
        let mut p = ran_file();
        p.start_filter("m.test.js::add");
        assert!(p.is_busy());
        let running: Vec<&str> = p
            .cases
            .iter()
            .filter(|c| c.status == TestStatus::Running)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(running, ["m.test.js::add::one", "m.test.js::add::two"]);
        assert_eq!(p.status_of("m.test.js::sub::x"), Some(TestStatus::Failed));
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Skipped),
            ("m.test.js::sub::x", TestStatus::Skipped),
        ] {
            p.apply_case(case(name, status));
        }
        p.on_finished(Some(true));
        assert_eq!(
            statuses(&p),
            [
                ("m.test.js::add::one", TestStatus::Passed),
                ("m.test.js::add::two", TestStatus::Skipped),
                ("m.test.js::sub::x", TestStatus::Failed),
            ]
        );

        // Filtered run with unknown cases keeps skips matching the filter and drops others.
        let mut fresh = TestingPanel::new();
        fresh.start_filter("one");
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Skipped),
            ("m.test.js::sub::x", TestStatus::Skipped),
            ("m.test.js::sub::one_more", TestStatus::Skipped),
        ] {
            fresh.apply_case(case(name, status));
        }
        fresh.on_finished(Some(true));
        assert_eq!(
            statuses(&fresh),
            [
                ("m.test.js::add::one", TestStatus::Passed),
                ("m.test.js::sub::one_more", TestStatus::Skipped),
            ]
        );
        assert_eq!(fresh.counts(), (1, 0, 1));

        // A full run after a scoped run records skips normally.
        p.on_busy_started(Activity::Running);
        p.apply_case(case("m.test.js::add::two", TestStatus::Skipped));
        assert_eq!(statuses(&p), [("m.test.js::add::two", TestStatus::Skipped)]);
    }

    /// Failed-run latch fires once and clears on reset or a new run; refused and unreported runs roll back pre-run statuses (#358).
    #[test]
    fn refused_and_unreported_runs_roll_back_prerun_state() {
        // #358: failed-run latch fires once per red run and is cleared by reset or a new run.
        let mut latch = TestingPanel::new();
        assert!(!latch.take_failed_run());
        latch.on_finished(Some(false));
        assert!(latch.take_failed_run());
        assert!(!latch.take_failed_run());
        latch.on_finished(Some(true));
        assert!(!latch.take_failed_run());
        latch.on_finished(None);
        assert!(!latch.take_failed_run());
        latch.on_finished(Some(false));
        latch.reset();
        assert!(!latch.take_failed_run());
        latch.on_finished(Some(false));
        latch.on_busy_started(Activity::Running);
        assert!(!latch.take_failed_run());

        // Refusal restores exact pre-run statuses, removes start-inserted cases, and latches once.
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for (n, st) in [
            ("m::a", TestStatus::Passed),
            ("m::b", TestStatus::Failed),
            ("m::c", TestStatus::Skipped),
        ] {
            p.apply_case(case(n, st));
        }
        p.on_finished(Some(false));
        p.start_filter("m::");
        p.on_refused();
        assert!(!p.is_busy());
        assert_eq!(
            statuses(&p),
            [
                ("m::a", TestStatus::Passed),
                ("m::b", TestStatus::Failed),
                ("m::c", TestStatus::Skipped),
            ]
        );
        assert!(p.take_refusal());
        assert!(!p.take_refusal());

        p.start_single("m::new");
        p.on_refused();
        assert!(p.status_of("m::new").is_none());
        assert!(p.take_refusal());

        // Reset drops both the refusal latch and prerun snapshot.
        p.start_single("m::stale");
        p.on_refused();
        p.reset();
        assert!(!p.take_refusal());
        p.apply_case(case("other::t", TestStatus::Passed));
        p.on_refused();
        assert_eq!(p.status_of("other::t"), Some(TestStatus::Passed));

        // Finished run rolls back unreported marks (restoring existing, removing inserted) and keeps reported results.
        let mut fin = TestingPanel::new();
        fin.on_busy_started(Activity::Running);
        fin.apply_case(case("m::a", TestStatus::Passed));
        fin.on_finished(Some(true));

        fin.start_single("m::a");
        fin.on_finished(Some(false));
        assert_eq!(fin.status_of("m::a"), Some(TestStatus::Passed));

        fin.start_single("m::renamed");
        fin.on_finished(Some(false));
        assert!(fin.status_of("m::renamed").is_none());

        fin.start_single("m::a");
        fin.apply_case(case("m::a", TestStatus::Failed));
        fin.on_finished(Some(false));
        assert_eq!(fin.status_of("m::a"), Some(TestStatus::Failed));
    }

    /// Cancelling a run restores pre-run marks, sets other running cases to `NotRun`, latches once, and hides the Stop control (#1534).
    #[test]
    fn cancelled_run_rolls_back_and_hides_stop_control() {
        let mut p = TestingPanel::new();
        let area = Rect::new(0, 0, 40, 10);
        let draw_summary = |p: &mut TestingPanel| {
            let mut buf = Buffer::empty(area);
            p.draw(&ViewCx::default(), area, &mut buf);
            row_text(&buf, area, 2)
        };

        assert!(!draw_summary(&mut p).contains("Stop"));
        assert_eq!(p.last_stop, Rect::default());

        p.on_busy_started(Activity::Running);
        let busy = draw_summary(&mut p);
        assert!(busy.contains("Running tests"), "{busy:?}");
        assert!(busy.contains("\u{25a0} Stop (s)"), "{busy:?}");
        assert_eq!(p.last_stop.y, 2);
        assert!(p.last_stop.width > 0);

        p.apply_case(case("m::a", TestStatus::Passed));
        p.on_finished(Some(true));
        p.take_finished();

        p.start_single("m::a");
        p.apply_case(case("m::hangs", TestStatus::Running));
        p.on_cancelled();
        assert!(!p.is_busy());
        assert_eq!(
            p.cases_for_test(),
            [
                (String::from("m::a"), TestStatus::Passed),
                (String::from("m::hangs"), TestStatus::NotRun),
            ]
        );
        assert_eq!(p.take_finished(), Some(None), "no verdict");
        assert!(p.take_cancelled());
        assert!(!p.take_cancelled(), "one status message per cancel");
        assert!(!p.take_refusal(), "a cancel is not a refusal");

        draw_summary(&mut p);
        assert_eq!(p.last_stop, Rect::default(), "gone once the run ends");
    }

    /// Unexplained discovery or run failures show a clickable output pointer clipped to narrow panels even over stale failures; explained failures do not (#845).
    #[test]
    fn unexplained_failures_summary_and_output_pointer() {
        let area = Rect::new(0, 0, 32, 10);
        let mut p = TestingPanel::new();

        // Empty failed discovery: summary + clickable pointer, no red-run latch or verdict.
        p.on_busy_started(Activity::Discovering);
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(row_text(&buf, area, 2).contains("Discovery failed"));
        assert!(row_text(&buf, area, 3).contains("see OUTPUT › Test Runner"));
        assert_eq!(
            (
                p.last_output_hint.x,
                p.last_output_hint.y,
                p.last_output_hint.width
            ),
            (2, 3, 24)
        );
        assert!(!p.take_failed_run());
        assert_eq!(p.take_finished(), Some(None));

        // Partial failed discovery: tally carries marker, tree shifts below the hint.
        p.on_busy_started(Activity::Discovering);
        p.apply_case(case("m::a", TestStatus::NotRun));
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(row_text(&buf, area, 2).contains("discovery failed"));
        assert!(p.last_output_hint.width > 0);
        assert_eq!(p.first_row_y, 4);

        // Working discovery clears marker and hint.
        p.on_busy_started(Activity::Discovering);
        p.on_finished(Some(true));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(row_text(&buf, area, 2).contains("Run All Tests (Enter)"));
        assert_eq!(p.last_output_hint, Rect::default());
        assert_eq!(p.take_finished(), Some(None));

        // Unexplained failed empty run gets the pointer; starting a new run clears it.
        p.on_busy_started(Activity::Running);
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(row_text(&buf, area, 2).contains("Run failed"));
        assert!(row_text(&buf, area, 3).contains("see OUTPUT › Test Runner"));
        p.start_single("m::a");
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert_eq!(p.last_output_hint, Rect::default());

        // Dead single run marks "run failed" over both a green tally and a lingering old failure.
        let wide = Rect::new(0, 0, 40, 10);
        let mut green = TestingPanel::new();
        green.on_busy_started(Activity::Running);
        green.apply_case(case("m::a", TestStatus::Passed));
        green.on_finished(Some(true));
        green.start_single("m::a");
        green.on_finished(Some(false));
        let mut buf = Buffer::empty(wide);
        green.draw(&ViewCx::default(), wide, &mut buf);
        assert!(row_text(&buf, wide, 2).contains("run failed"));

        let mut stale = TestingPanel::new();
        stale.on_busy_started(Activity::Running);
        stale.apply_case(case("m::old", TestStatus::Failed));
        stale.apply_case(case("m::b", TestStatus::Passed));
        stale.on_finished(Some(false));
        stale.start_single("m::b");
        stale.on_finished(Some(false));
        let mut buf = Buffer::empty(wide);
        stale.draw(&ViewCx::default(), wide, &mut buf);
        assert!(row_text(&buf, wide, 2).contains("run failed"));

        // Explained red run (failure reported in this run) gets no output pointer.
        let mut explained = TestingPanel::new();
        explained.on_busy_started(Activity::Running);
        explained.apply_case(case("m::a", TestStatus::Failed));
        explained.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        explained.draw(&ViewCx::default(), area, &mut buf);
        let screen: String = (0..area.height).map(|y| row_text(&buf, area, y)).collect();
        assert!(!explained.failed_unexplained());
        assert!(!screen.contains("OUTPUT"), "{screen:?}");
        assert_eq!(explained.last_output_hint, Rect::default());
        assert_eq!(explained.first_row_y, 3);
        assert!(explained.take_failed_run());

        // Narrow panel clips both the pointer text and its click rect short of the watch glyphs.
        let narrow = Rect::new(0, 0, 16, 8);
        let mut np = TestingPanel::new();
        np.on_busy_started(Activity::Discovering);
        np.on_finished(Some(false));
        let mut buf = Buffer::empty(narrow);
        np.draw(&ViewCx::default(), narrow, &mut buf);
        let hint = np.last_output_hint;
        let drawn: String = (hint.x..hint.x + hint.width)
            .map(|x| buf[(x, hint.y)].symbol())
            .collect();
        assert_eq!(drawn, "see OUTPUT");
        assert!(hint.x + hint.width < np.last_watch_all.x, "{hint:?}");
        assert_eq!(buf[(hint.x + hint.width, hint.y)].symbol(), " ");
    }

    /// Double-width characters in a test name must clip to display columns,
    /// not chars: counting chars lets a CJK name paint twice its budget and
    /// overwrite the scrollbar lane and the panel's right border.
    #[test]
    fn wide_characters_never_bleed_past_the_scrollbar_lane() {
        // Boxed, so the right border is there to survive.
        let cx = ViewCx {
            theme: Theme::BLACK,
            ..ViewCx::default()
        };
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(case(
            "套件::测试用例的名字很长很长很长很长很长",
            TestStatus::Passed,
        ));
        p.on_finished(Some(true));

        // The buffer is the whole frame, wider than the panel: ratatui only
        // clips at the frame edge, so the panel must clip itself.
        let area = Rect::new(0, 0, 20, 10);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 10));
        p.draw(&cx, area, &mut buf);
        for y in 1..9 {
            assert_eq!(
                buf[(19, y)].symbol(),
                "│",
                "the right border at row {y} must survive a wide-char name"
            );
        }
        let bled: String = (20..40).map(|x| buf[(x, 4)].symbol()).collect();
        assert_eq!(
            bled.trim(),
            "",
            "nothing may paint past the panel into the neighbouring pane"
        );
    }

    /// Clicking status glyphs runs cases or suites, clicking case names reveals source, and header names or borders stay inert.
    #[test]
    fn glyph_clicks_run_and_name_clicks_show() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for n in ["m::a", "m::b"] {
            p.apply_case(case(n, TestStatus::Passed));
        }
        p.on_finished(Some(true));
        p.last_area = Rect::new(0, 0, 30, 10);
        p.first_row_y = 3;
        p.viewport_rows = 5;
        p.build_rows();

        assert_eq!(p.hit_at(3, 4), Some(RowHit::RunCase("m::a".into())));
        assert_eq!(p.hit_at(10, 4), Some(RowHit::ShowCase("m::a".into())));
        assert_eq!(p.hit_at(10, 5), Some(RowHit::ShowCase("m::b".into())));
        assert_eq!(p.hit_at(2, 3), Some(RowHit::RunSuite("m".into())));
        assert_eq!(p.hit_at(10, 3), None);
        assert_eq!(p.hit_at(0, 3), None, "left border on a suite header");
        assert_eq!(p.hit_at(0, 4), None, "left border on a case row");
        assert_eq!(p.hit_at(29, 4), None, "right border on a case row");
        assert_eq!(p.hit_at(3, 2), None);
        assert_eq!(p.hit_at(3, 9), None);
    }

    /// Watch and coverage columns resolve suite and case clicks, highlight watched eyes, and show right-aligned suite coverage percentages (#263).
    #[test]
    fn watch_and_coverage_columns_render_and_hit_test() {
        use crate::testing::watch::WatchScope;

        let mut panel = TestingPanel::new();
        for n in ["parse::tests::a", "parse::tests::b"] {
            panel.apply_case(case(n, TestStatus::Passed));
        }
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let eye = area.width - 3;
        let cover = area.width - 5;
        let body = panel.first_row_y;

        assert_eq!(
            panel.hit_at(eye, body),
            Some(RowHit::ToggleWatch(WatchScope::Suite(
                "parse::tests".into()
            )))
        );
        assert_eq!(
            panel.hit_at(eye, body + 1),
            Some(RowHit::ToggleWatch(WatchScope::Test(
                "parse::tests::a".into()
            )))
        );
        assert_eq!(
            panel.hit_at(eye - 1, body + 1),
            Some(RowHit::ShowCase("parse::tests::a".into()))
        );
        assert_eq!(panel.last_watch_all, Rect::new(eye, 1, 1, 1));

        assert_eq!(
            panel.hit_at(cover, body),
            Some(RowHit::CoverSuite("parse::tests".into()))
        );
        assert_eq!(
            panel.hit_at(cover, body + 1),
            Some(RowHit::CoverCase("parse::tests::a".into()))
        );
        assert_eq!(panel.last_cover_all, Rect::new(cover, 1, 1, 1));
        assert_eq!(buf[(cover, body)].symbol(), GLYPH_COVERAGE.to_string());
        assert!(!row_text(&buf, area, body).contains('%'));

        // Watched row paints its eye in accent; coverage report displays right-aligned percentage.
        panel
            .watch
            .toggle(WatchScope::Test("parse::tests::a".into()));
        panel.on_coverage(Ok(crate::testing::coverage::Coverage::from_lcov(
            "SF:src/parse.rs\nDA:1,1\nDA:2,1\nDA:3,0\nDA:4,1\nend_of_record\n",
            std::path::Path::new("/w"),
        )));
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        assert_eq!(buf[(eye, body + 1)].fg, ViewCx::default().theme.accent());
        assert_ne!(buf[(eye, body + 2)].fg, ViewCx::default().theme.accent());
        let header = row_text(&buf, area, body);
        let cells: String = (cover - 4..cover)
            .map(|x| buf[(x, body)].symbol())
            .collect();
        assert_eq!(cells, "75% ", "right-aligned against the glyph: {header:?}");
        assert!(header.contains("parse::tests"), "{header:?}");
    }

    /// Status-bar `run_outcome` and screen-reader `spoken_outcome` report only the current run's counts and first failure (#856, #1547).
    #[test]
    fn run_outcome_and_spoken_outcome_report_current_run_only() {
        let mut p = TestingPanel::new();
        p.apply_case(case("m::old", TestStatus::Failed));
        p.apply_case(case("m::skip", TestStatus::NotRun));

        p.start_single("m::a");
        p.apply_case(case("m::a", TestStatus::Passed));
        p.on_finished(Some(true));
        assert_eq!(p.run_outcome("a", true, 0.42), "a passed (0.4 s)");

        p.start_single("m::old");
        p.apply_case(case("m::old", TestStatus::Failed));
        p.on_finished(Some(false));
        assert_eq!(p.run_outcome("old", false, 2.0), "old failed (2.0 s)");

        p.start_single("m::skip");
        p.apply_case(case("m::skip", TestStatus::Skipped));
        p.on_finished(Some(true));
        assert_eq!(p.run_outcome("skip", true, 0.1), "skip skipped (0.1 s)");

        p.start_filter("m::");
        for (name, status) in [
            ("m::a", TestStatus::Failed),
            ("m::old", TestStatus::Passed),
            ("m::skip", TestStatus::Passed),
        ] {
            p.apply_case(case(name, status));
        }
        p.on_finished(Some(false));
        assert_eq!(
            p.run_outcome("suite m", false, 1.26),
            "suite m: 1 failed, 2 passed (1.3 s)"
        );

        p.start_single("m::a");
        p.on_finished(Some(false));
        assert_eq!(
            p.run_outcome("a", false, 9.0),
            "Run failed — see OUTPUT › Test Runner"
        );
        p.start_single("m::gone");
        p.on_finished(Some(true));
        assert_eq!(
            p.run_outcome("gone", true, 0.1),
            "gone: no test ran (0.1 s)"
        );

        // #1547: spoken outcome lists counts and this run's first failure only.
        let mut sp = TestingPanel::new();
        sp.start_filter("m::");
        for (name, status) in [
            ("m::a", TestStatus::Passed),
            ("m::b", TestStatus::Failed),
            ("m::c", TestStatus::Failed),
            ("m::d", TestStatus::Skipped),
        ] {
            sp.apply_case(case(name, status));
        }
        sp.on_finished(Some(false));
        assert_eq!(
            sp.spoken_outcome(false),
            "Tests finished: 2 failed, 1 passed, 1 skipped. First failure: m::b"
        );
        sp.start_single("m::a");
        sp.apply_case(case("m::a", TestStatus::Passed));
        sp.on_finished(Some(true));
        assert_eq!(sp.spoken_outcome(true), "Tests finished: 1 passed");
        assert_eq!(sp.run_first_failure(), None);

        sp.start_single("m::a");
        sp.on_finished(Some(false));
        assert_eq!(
            sp.spoken_outcome(false),
            "Test run failed, see OUTPUT, Test Runner"
        );

        // Red rerun of a later-sorted test names that test, not older m::b.
        sp.start_single("m::z");
        sp.apply_case(case("m::z", TestStatus::Failed));
        sp.on_finished(Some(false));
        assert_eq!(sp.run_first_failure().as_deref(), Some("m::z"));
        assert_eq!(
            sp.spoken_outcome(false),
            "Tests finished: 1 failed. First failure: m::z"
        );
    }

    /// #955: once a quiet discovery finds no runner, the empty panel says
    /// so and names the files it looked for, instead of offering
    /// "Run All Tests (Enter)"; a panel that already holds tests ignores it.
    #[test]
    fn an_empty_panel_with_no_runner_says_none_was_detected() {
        let area = Rect::new(0, 0, 90, 8);
        let lines = |p: &mut TestingPanel| {
            let mut buf = Buffer::empty(area);
            p.draw(&ViewCx::default(), area, &mut buf);
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let mut p = TestingPanel::new();
        let before = lines(&mut p);
        assert!(
            before.iter().any(|l| l.contains("Run All Tests (Enter)")),
            "{before:?}"
        );
        assert!(p.on_no_runner(), "the first no-runner marker redraws");
        assert!(!p.on_no_runner(), "a repeat changes nothing");
        let after = lines(&mut p);
        assert!(
            after.iter().any(|l| l.contains("No test runner detected")),
            "{after:?}"
        );
        assert!(after.iter().any(|l| l.contains("conftest.py")), "{after:?}");
        assert!(
            !after.iter().any(|l| l.contains("Run All Tests (Enter)")),
            "{after:?}"
        );

        let mut with_cases = TestingPanel::new();
        with_cases.on_busy_started(Activity::Running);
        with_cases.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Passed,
        });
        with_cases.on_finished(Some(true));
        assert!(!with_cases.on_no_runner());
        let kept = lines(&mut with_cases);
        assert!(
            !kept.iter().any(|l| l.contains("No test runner detected")),
            "{kept:?}"
        );
    }

    /// #1383: when a single-test run exits cleanly (`ok == Some(true)`) without
    /// reporting a result for the requested case (filter matched nothing), its
    /// stale previous status is cleared to `NotRun` instead of staying Failed.
    #[test]
    fn unmatched_single_test_run_clears_stale_status_to_not_run() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "src/lib.rs - add (line 3)".into(),
            status: TestStatus::Failed,
        });
        p.on_finished(Some(false));

        // Clean exit with no case reported -> filter matched nothing -> NotRun.
        p.start_single("src/lib.rs - add (line 3)");
        p.on_finished(Some(true));
        let case = p
            .cases
            .iter()
            .find(|c| c.name == "src/lib.rs - add (line 3)")
            .unwrap();
        assert_eq!(
            case.status,
            TestStatus::NotRun,
            "unmatched single-test run must clear stale Failed status"
        );
        assert_eq!(
            p.run_outcome("add (line 3)", true, 0.2),
            "add (line 3): no test ran (0.2 s)"
        );
    }

    /// #982: a nested module sorting alphabetically between a suite's tests
    /// (`tests::div_zero`, `tests::nested::inner_ok`, `tests::slow`) must emit
    /// ONE `tests` header with all of its cases grouped together, and failed
    /// rows show their inline failure reason when space permits.
    #[test]
    fn nested_module_does_not_split_parent_suite_and_failed_row_shows_reason() {
        let mut p = TestingPanel::new();
        for (name, status) in [
            ("tests::adds", TestStatus::Passed),
            ("tests::adds_wrong", TestStatus::Failed),
            ("tests::div_zero", TestStatus::Passed),
            ("tests::nested::inner_ok", TestStatus::Passed),
            ("tests::slow", TestStatus::Skipped),
        ] {
            p.apply_case(TestCase {
                name: name.into(),
                status,
            });
        }
        p.set_failure(
            "tests::adds_wrong".into(),
            crate::testing::failure_site::Failure {
                reason: "assertion failed: math is broken".into(),
                site: None,
            },
        );
        let area = Rect::new(0, 0, 70, 12);
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);

        let headers: Vec<&str> = p
            .rows
            .iter()
            .filter_map(|r| match r {
                RenderRow::Header(i) => p.cases[*i].suite_and_leaf().0,
                RenderRow::Case(_) => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec!["tests", "tests::nested"],
            "each suite gets exactly one header"
        );

        let lines: Vec<String> = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("adds_wrong") && l.contains("math is broken")),
            "failed row shows inline reason:\n{}",
            lines.join("\n")
        );
    }

    /// A second harness reporting pass or skip for the same test name during
    /// the same run must keep both the Failed status and its recorded failure
    /// details, while a later passing rerun clears them.
    #[test]
    fn rejected_same_run_downgrade_preserves_failure_details() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "tests::shared".into(),
            status: TestStatus::Failed,
        });
        p.set_failure(
            "tests::shared".into(),
            crate::testing::failure_site::Failure {
                reason: "assertion failed: left != right".into(),
                site: None,
            },
        );
        p.apply_case(TestCase {
            name: "tests::shared".into(),
            status: TestStatus::Passed,
        });
        p.apply_case(TestCase {
            name: "tests::shared".into(),
            status: TestStatus::Skipped,
        });
        assert_eq!(
            p.failure_reason("tests::shared"),
            Some("assertion failed: left != right"),
            "rejected same-run pass/skip must preserve cached failure details"
        );
        p.on_finished(Some(false));
        assert_eq!(
            p.failure_reason("tests::shared"),
            Some("assertion failed: left != right")
        );

        // A later passing rerun clears the failure once accepted.
        p.start_single("tests::shared");
        p.apply_case(TestCase {
            name: "tests::shared".into(),
            status: TestStatus::Passed,
        });
        assert_eq!(p.failure_reason("tests::shared"), None);
    }
}
