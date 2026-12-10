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
    coverage_error: Option<crate::testing::worker::CoverageError>,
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
            if c.name.contains(pattern) {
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
                    .is_some_and(|f| case.name.contains(f)),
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
                let downgrade = self.activity == Activity::Running
                    && self.cases[i].status == TestStatus::Failed
                    && !matches!(case.status, TestStatus::Failed | TestStatus::Running);
                if !downgrade {
                    self.cases[i].status = case.status;
                }
            }
            Err(i) => self.cases.insert(i, case),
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
        result: Result<crate::testing::coverage::Coverage, crate::testing::worker::CoverageError>,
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
    pub fn take_coverage_error(&mut self) -> Option<crate::testing::worker::CoverageError> {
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

    #[cfg(test)]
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

    pub(crate) fn counts(&self) -> (usize, usize, usize) {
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
    #[cfg(test)]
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

    /// Build the flat render-row list: a header per suite followed by its cases,
    /// in the cases' sorted order.
    fn build_rows(&mut self) {
        self.rows.clear();
        let mut last_suite: Option<String> = None;
        for (i, case) in self.cases.iter().enumerate() {
            let (suite, _) = case.suite_and_leaf();
            let suite = suite.unwrap_or("(root)");
            if last_suite.as_deref() != Some(suite) {
                self.rows.push(RenderRow::Header(i));
                last_suite = Some(suite.to_string());
            }
            self.rows.push(RenderRow::Case(i));
        }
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
        buf.set_string(
            inner.x + 1,
            inner.y,
            "TESTING",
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
                    buf.set_stringn(
                        inner.x + 4,
                        y,
                        leaf,
                        row_avail(inner.x + 4),
                        Style::default().fg(cx.theme.ui(COLOR_CASE)),
                    );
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

    #[test]
    fn failed_count_reflects_applied_cases() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Passed,
        });
        p.apply_case(TestCase {
            name: "m::b".into(),
            status: TestStatus::Failed,
        });
        p.apply_case(TestCase {
            name: "m::c".into(),
            status: TestStatus::Failed,
        });
        assert_eq!(p.failed_count(), 2);
        // Re-applying a name updates in place, never duplicates. (Shown with a
        // Running case: a reported failure is deliberately NOT downgraded — see
        // `a_duplicate_name_from_another_harness_cannot_erase_the_failure`.)
        p.apply_case(TestCase {
            name: "m::d".into(),
            status: TestStatus::Running,
        });
        assert_eq!(p.cases.len(), 4);
        p.apply_case(TestCase {
            name: "m::d".into(),
            status: TestStatus::Passed,
        });
        assert_eq!(p.failed_count(), 2);
        assert_eq!(p.cases.len(), 4);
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
            p.apply_case(TestCase {
                name: name.into(),
                status,
            });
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

    /// #1371: vitest runs one test as its whole file under `-t` and reports
    /// the rest `# SKIP` (jest: `pending`). Those rows keep their results.
    #[test]
    fn running_one_js_test_keeps_the_rest_of_its_files_results() {
        let mut p = ran_file();
        p.start_single("m.test.js::add::one");
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Skipped),
            ("m.test.js::sub::x", TestStatus::Skipped),
        ] {
            p.apply_case(TestCase {
                name: name.into(),
                status,
            });
        }
        p.on_finished(Some(true));
        assert_eq!(
            statuses(&p),
            vec![
                ("m.test.js::add::one", TestStatus::Passed),
                ("m.test.js::add::two", TestStatus::Passed),
                ("m.test.js::sub::x", TestStatus::Failed),
            ]
        );
        assert_eq!(p.counts(), (2, 1, 0), "the header tally is unchanged");
    }

    /// #1371, a suite: tests outside it keep their results, while a test
    /// inside it that really is skipped (`test.skip`) still shows skipped.
    #[test]
    fn a_suite_run_skips_only_inside_the_suite() {
        let mut p = ran_file();
        p.start_filter("m.test.js::add");
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Skipped),
            ("m.test.js::sub::x", TestStatus::Skipped),
        ] {
            p.apply_case(TestCase {
                name: name.into(),
                status,
            });
        }
        p.on_finished(Some(true));
        assert_eq!(
            statuses(&p),
            vec![
                ("m.test.js::add::one", TestStatus::Passed),
                ("m.test.js::add::two", TestStatus::Skipped),
                ("m.test.js::sub::x", TestStatus::Failed),
            ]
        );
    }

    /// #1371 negative: Run All still takes every skip the runner reports,
    /// and once a scoped run ends the next full run is not filtered.
    #[test]
    fn a_full_run_after_a_scoped_one_still_records_skips() {
        let mut p = ran_file();
        p.start_single("m.test.js::add::one");
        p.on_finished(Some(true));
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m.test.js::add::two".into(),
            status: TestStatus::Skipped,
        });
        assert_eq!(
            statuses(&p),
            vec![("m.test.js::add::two", TestStatus::Skipped)]
        );
    }

    /// #1371, a run at the cursor right after a discovery that listed only
    /// the file: jest reports every test outside the filter as `pending`,
    /// none of them known yet. Only a skip the filter selects is a result.
    #[test]
    fn a_filtered_run_drops_unknown_skips_outside_the_filter() {
        let mut p = TestingPanel::new();
        p.start_filter("one");
        for (name, status) in [
            ("m.test.js::add::one", TestStatus::Passed),
            ("m.test.js::add::two", TestStatus::Skipped),
            ("m.test.js::sub::x", TestStatus::Skipped),
            ("m.test.js::sub::one_more", TestStatus::Skipped),
        ] {
            p.apply_case(TestCase {
                name: name.into(),
                status,
            });
        }
        p.on_finished(Some(true));
        assert_eq!(
            statuses(&p),
            vec![
                ("m.test.js::add::one", TestStatus::Passed),
                ("m.test.js::sub::one_more", TestStatus::Skipped),
            ]
        );
        assert_eq!(p.counts(), (1, 0, 1));
        // A single-test run takes no skip for a name it never marked.
        let mut p = ran_file();
        p.start_single("m.test.js::add::one");
        p.apply_case(TestCase {
            name: "m.test.js::new::later".into(),
            status: TestStatus::Skipped,
        });
        assert!(!p.cases.iter().any(|c| c.name == "m.test.js::new::later"));
    }

    /// libtest prints only `test <path> ... <outcome>` on stdout; the harness
    /// it belongs to ("Running unittests src/lib.rs (…)") is cargo's, on
    /// stderr, a different stream read by a different thread. So two harnesses
    /// in one `cargo test --no-fail-fast` — an ordinary workspace, and croft
    /// always passes that flag — report the same name into one row. Verified
    /// against real cargo output: a failing `a` and a passing `b` emit
    /// "test tests::works ... FAILED" then "test tests::works ... ok".
    /// The row stands for both, so it has to carry the worse outcome; letting
    /// the pass land turned a genuinely failing run green, with no beaker badge
    /// and no "run failed" marker (`run_reported_failed` had already latched,
    /// which suppresses it).
    #[test]
    fn a_duplicate_name_from_another_harness_cannot_erase_the_failure() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "tests::works".into(),
            status: TestStatus::Failed,
        });
        p.apply_case(TestCase {
            name: "tests::works".into(),
            status: TestStatus::Passed,
        });
        assert_eq!(p.cases.len(), 1, "the two harnesses share one row");
        assert_eq!(
            p.failed_count(),
            1,
            "and that row must still report the failure"
        );
    }

    /// The no-downgrade rule must not swallow a run-start mark: `start_single`
    /// sets `Running` THROUGH `apply_case`, so a guard that also blocked that
    /// left the row red, hid the Running dot, and then discarded the pass —
    /// making a fixed test impossible to clear by re-running it.
    #[test]
    fn re_running_a_failed_test_can_still_turn_it_green() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "tests::works".into(),
            status: TestStatus::Failed,
        });
        p.on_finished(Some(false));
        // The user fixes the test and clicks the row's play glyph.
        p.start_single("tests::works");
        assert_eq!(
            p.cases[0].status,
            TestStatus::Running,
            "the run-start mark must land, or there is no sign a run began"
        );
        p.apply_case(TestCase {
            name: "tests::works".into(),
            status: TestStatus::Passed,
        });
        p.on_finished(Some(true));
        assert_eq!(p.failed_count(), 0, "the fixed test must go green");
    }

    /// The no-downgrade rule is scoped to a run. Discovery re-lists the tree
    /// with every case NotRun, and a stale Failed from an earlier run must not
    /// survive that.
    #[test]
    fn discovery_still_clears_a_previous_runs_failure() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "tests::works".into(),
            status: TestStatus::Failed,
        });
        p.on_finished(Some(false));
        p.on_busy_started(Activity::Discovering);
        p.apply_case(TestCase {
            name: "tests::works".into(),
            status: TestStatus::NotRun,
        });
        assert_eq!(p.failed_count(), 0);
    }

    /// The failed-run latch (#358) fires once per red run and never for a
    /// run that was superseded before the tick consumed it.
    #[test]
    fn the_failed_run_latch_fires_once_and_is_cleared_by_a_new_run() {
        let mut p = TestingPanel::new();
        assert!(!p.take_failed_run(), "nothing has run");
        p.on_finished(Some(false));
        assert!(p.take_failed_run(), "a red run latches");
        assert!(!p.take_failed_run(), "and is consumed once");
        p.on_finished(Some(true));
        assert!(!p.take_failed_run(), "a green run does not latch");
        p.on_finished(None);
        assert!(!p.take_failed_run(), "discovery does not latch");
        // A red run superseded before the tick drained it: a re-root or a
        // new run clears it, the way the refusal latch is cleared.
        p.on_finished(Some(false));
        p.reset();
        assert!(!p.take_failed_run(), "reset clears the latch");
        p.on_finished(Some(false));
        p.on_busy_started(Activity::Running);
        assert!(!p.take_failed_run(), "a new run clears the latch");
    }

    #[test]
    fn start_single_marks_one_case_running_without_clearing_the_tree() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for n in ["m::a", "m::b", "m::c"] {
            p.apply_case(TestCase {
                name: n.into(),
                status: TestStatus::Passed,
            });
        }
        p.on_finished(Some(true));

        p.start_single("m::b");

        assert!(p.is_busy(), "a single-test run enters the busy state");
        assert_eq!(p.cases.len(), 3, "the rest of the tree is preserved");
        let b = p.cases.iter().find(|c| c.name == "m::b").unwrap();
        assert_eq!(b.status, TestStatus::Running, "only the target is Running");
    }

    /// A worker refusal (runner disabled between the app's check and the
    /// queue drain) must restore the tree EXACTLY as it was before the
    /// `start_*` call painted Running marks: earlier Passed/Failed/Skipped
    /// results come back (not a demotion to NotRun), a case the start
    /// inserted disappears again, and one refusal is latched for the app's
    /// status line.
    #[test]
    fn a_refused_run_restores_prerun_statuses_and_latches_once() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for (n, st) in [
            ("m::a", TestStatus::Passed),
            ("m::b", TestStatus::Failed),
            ("m::c", TestStatus::Skipped),
        ] {
            p.apply_case(TestCase {
                name: n.into(),
                status: st,
            });
        }
        p.on_finished(Some(false));
        p.start_filter("m::");

        p.on_refused();

        assert!(!p.is_busy(), "a refusal returns the panel to idle");
        for (n, st) in [
            ("m::a", TestStatus::Passed),
            ("m::b", TestStatus::Failed),
            ("m::c", TestStatus::Skipped),
        ] {
            let c = p.cases.iter().find(|c| c.name == n).unwrap();
            assert_eq!(
                c.status, st,
                "{n} must get its pre-run result back, not NotRun"
            );
        }
        assert!(p.take_refusal(), "the refusal is latched for the app");
        assert!(!p.take_refusal(), "and consumed exactly once");

        // A single-run of a test the tree didn't know inserts it Running;
        // the refusal must remove it again, not leave a phantom NotRun row.
        p.start_single("m::new");
        p.on_refused();
        assert!(
            !p.cases.iter().any(|c| c.name == "m::new"),
            "a start-inserted case disappears again on refusal"
        );
        assert!(p.take_refusal());

        // A re-root (Explorer Make Root) drops both the latch and the
        // snapshot: neither a stale no-runner status nor an old workspace's
        // rollback may leak into the new project.
        p.start_single("m::stale");
        p.on_refused();
        p.reset();
        assert!(!p.take_refusal(), "reset clears the refusal latch");
        p.apply_case(TestCase {
            name: "other::t".into(),
            status: TestStatus::Passed,
        });
        p.on_refused();
        let t = p.cases.iter().find(|c| c.name == "other::t").unwrap();
        assert_eq!(
            t.status,
            TestStatus::Passed,
            "reset drops the old snapshot, so a later refusal restores nothing"
        );
    }

    /// A run can complete without ever reporting a case it marked Running: a
    /// compile error (diagnostics only, no `test ...` lines), a test renamed
    /// since discovery (`--exact` matches nothing), a suite whose module no
    /// longer builds. The finish must roll those marks back like a refusal
    /// does, or the accent dot spins forever on a run that already died.
    #[test]
    fn a_finished_run_rolls_back_cases_that_never_reported() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Passed,
        });
        p.on_finished(Some(true));

        // Compile error: the run reports nothing for the marked case.
        p.start_single("m::a");
        p.on_finished(Some(false));
        let a = p.cases.iter().find(|c| c.name == "m::a").unwrap();
        assert_eq!(
            a.status,
            TestStatus::Passed,
            "a case the run never reported gets its old result back"
        );

        // A start-inserted case disappears again instead of lingering.
        p.start_single("m::renamed");
        p.on_finished(Some(false));
        assert!(
            !p.cases.iter().any(|c| c.name == "m::renamed"),
            "a case the start inserted is removed when the run never reports it"
        );

        // A case that DID report keeps its fresh result, not the snapshot.
        p.start_single("m::a");
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Failed,
        });
        p.on_finished(Some(false));
        let a = p.cases.iter().find(|c| c.name == "m::a").unwrap();
        assert_eq!(a.status, TestStatus::Failed);
    }

    /// A failed run whose failure never reached the tree (compile error, zero
    /// matching tests) must still be visible: the summary carries a "run
    /// failed" marker whenever the runner exited nonzero but no case shows
    /// Failed. Without it the panel silently keeps the old green tally.
    #[test]
    fn a_failed_run_with_no_reported_failure_is_visible_in_the_summary() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Passed,
        });
        p.on_finished(Some(true));
        p.start_single("m::a");
        p.on_finished(Some(false)); // compile error: nothing reported

        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        let summary: String = (0..40).map(|x| buf[(x, 2)].symbol()).collect();
        assert!(
            summary.contains("run failed"),
            "a nonzero exit with no Failed case must say so, got {summary:?}"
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

        // Negative: a panel that already lists tests keeps them.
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

    /// #1534: a cancelled run puts back what a single run marked, marks a
    /// case that started but never reported as not run, ends with no
    /// verdict, and latches the cancel once.
    #[test]
    fn a_cancelled_run_marks_unreported_cases_not_run() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Passed,
        });
        p.on_finished(Some(true));
        p.take_finished();
        p.start_single("m::a");
        p.apply_case(TestCase {
            name: "m::hangs".into(),
            status: TestStatus::Running,
        });
        p.on_cancelled();
        assert!(!p.is_busy());
        assert_eq!(
            p.cases_for_test(),
            vec![
                (String::from("m::a"), TestStatus::Passed),
                (String::from("m::hangs"), TestStatus::NotRun),
            ]
        );
        assert_eq!(p.take_finished(), Some(None), "no verdict");
        assert!(p.take_cancelled());
        assert!(!p.take_cancelled(), "one status message per cancel");
        assert!(!p.take_refusal(), "a cancel is not a refusal");
    }

    /// #1534: the Stop control shows while a run is in flight, and not when
    /// the view is idle.
    #[test]
    fn the_stop_control_shows_only_while_busy() {
        let mut p = TestingPanel::new();
        let area = Rect::new(0, 0, 40, 10);
        let summary = |p: &mut TestingPanel| {
            let mut buf = Buffer::empty(area);
            p.draw(&ViewCx::default(), area, &mut buf);
            (0..40).map(|x| buf[(x, 2)].symbol()).collect::<String>()
        };
        let idle = summary(&mut p);
        assert!(!idle.contains("Stop"), "{idle:?}");
        assert_eq!(p.last_stop, Rect::default());
        p.on_busy_started(Activity::Running);
        let busy = summary(&mut p);
        assert!(busy.contains("Running tests"), "{busy:?}");
        assert!(busy.contains("\u{25a0} Stop (s)"), "{busy:?}");
        assert_eq!(p.last_stop.y, 2);
        assert!(p.last_stop.width > 0);
        p.on_cancelled();
        summary(&mut p);
        assert_eq!(p.last_stop, Rect::default(), "gone once the run ends");
    }

    /// A run that dies unreported must stay visible even when an OLD failure
    /// lingers in the tree: gating the marker on `failed == 0` let a stale
    /// Failed case suppress "run failed", leaving a tally that reads as if
    /// the run completed.
    #[test]
    fn a_dead_run_is_still_marked_when_an_old_failure_lingers() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m::old".into(),
            status: TestStatus::Failed,
        });
        p.apply_case(TestCase {
            name: "m::b".into(),
            status: TestStatus::Passed,
        });
        p.on_finished(Some(false));
        p.start_single("m::b");
        p.on_finished(Some(false)); // died before reporting anything

        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        let summary: String = (0..40).map(|x| buf[(x, 2)].symbol()).collect();
        assert!(
            summary.contains("run failed"),
            "a dead run must not hide behind a stale failure, got {summary:?}"
        );
    }

    /// Double-width characters in a test name must clip to display columns,
    /// not chars: counting chars lets a CJK name paint twice its budget and
    /// overwrite the scrollbar lane and the panel's right border.
    #[test]
    fn wide_characters_never_bleed_past_the_scrollbar_lane() {
        let mut cx = ViewCx::default();
        let mut p = TestingPanel::new();
        // Boxed, so the right border is there to survive.
        cx.theme = Theme::BLACK;
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "套件::测试用例的名字很长很长很长很长很长".into(),
            status: TestStatus::Passed,
        });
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

    #[test]
    fn glyph_clicks_run_and_name_clicks_show() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for n in ["m::a", "m::b"] {
            p.apply_case(TestCase {
                name: n.into(),
                status: TestStatus::Passed,
            });
        }
        p.on_finished(Some(true));
        // Mirror render's geometry: border at x=0 so inner.x = 1; the tree
        // starts at first_row_y with Header(m), Case(a), Case(b).
        p.last_area = Rect::new(0, 0, 30, 10);
        p.first_row_y = 3;
        p.viewport_rows = 5;
        p.build_rows();

        // Case rows: glyph column (inner.x+2 .. inner.x+4) runs, the name shows.
        assert_eq!(p.hit_at(3, 4), Some(RowHit::RunCase("m::a".into())));
        assert_eq!(p.hit_at(10, 4), Some(RowHit::ShowCase("m::a".into())));
        assert_eq!(p.hit_at(10, 5), Some(RowHit::ShowCase("m::b".into())));
        // Suite header: only its play glyph (inner.x+1 .. inner.x+3) runs; the
        // name itself is inert so a stray click never kicks a whole suite.
        assert_eq!(p.hit_at(2, 3), Some(RowHit::RunSuite("m".into())));
        assert_eq!(p.hit_at(10, 3), None);
        // The pane's border columns are chrome, not tree: a click on the
        // left border must never run a suite or a case, and one on the
        // right border must never jump to a case's source.
        assert_eq!(p.hit_at(0, 3), None, "left border on a suite header");
        assert_eq!(p.hit_at(0, 4), None, "left border on a case row");
        assert_eq!(p.hit_at(29, 4), None, "right border on a case row");
        // Outside the tree: nothing.
        assert_eq!(p.hit_at(3, 2), None);
        assert_eq!(p.hit_at(3, 9), None);
    }

    #[test]
    fn start_filter_marks_the_whole_suite_running_and_leaves_others() {
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        for n in ["suite_a::one", "suite_a::two", "suite_b::three"] {
            p.apply_case(TestCase {
                name: n.into(),
                status: TestStatus::Passed,
            });
        }
        p.on_finished(Some(true));

        p.start_filter("suite_a");

        assert!(p.is_busy());
        let running: Vec<&str> = p
            .cases
            .iter()
            .filter(|c| c.status == TestStatus::Running)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(running, ["suite_a::one", "suite_a::two"]);
        let other = p.cases.iter().find(|c| c.name == "suite_b::three").unwrap();
        assert_eq!(other.status, TestStatus::Passed, "other suites untouched");
    }

    #[test]
    fn the_watch_column_toggles_the_row_under_it_and_names_stop_before_it() {
        use crate::testing::watch::WatchScope;
        let mut panel = TestingPanel::new();
        for n in ["parse::a", "parse::b"] {
            panel.apply_case(crate::testing::model::TestCase {
                name: n.into(),
                status: TestStatus::Passed,
            });
        }
        let area = Rect::new(0, 0, 30, 10);
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let eye = area.width - 3;
        let body = panel.first_row_y;
        assert_eq!(
            panel.hit_at(eye, body),
            Some(RowHit::ToggleWatch(WatchScope::Suite("parse".into())))
        );
        assert_eq!(
            panel.hit_at(eye, body + 1),
            Some(RowHit::ToggleWatch(WatchScope::Test("parse::a".into())))
        );
        // One column left of the eye is the row's own hit, as before.
        assert_eq!(
            panel.hit_at(eye - 1, body + 1),
            Some(RowHit::ShowCase("parse::a".into()))
        );
        assert_eq!(panel.last_watch_all, Rect::new(eye, 1, 1, 1));
        // A watched row's eye is drawn in the accent colour.
        panel.watch.toggle(WatchScope::Test("parse::a".into()));
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        assert_eq!(buf[(eye, body + 1)].fg, ViewCx::default().theme.accent());
        assert_ne!(buf[(eye, body + 2)].fg, ViewCx::default().theme.accent());
    }

    #[test]
    fn the_coverage_column_runs_its_row_with_coverage_and_suites_show_their_percentage() {
        // #263: a coverage glyph two columns left of each eye (and one in
        // the header) runs that scope with coverage; a suite whose file is
        // in the last report shows its percentage before the glyph.
        let mut panel = TestingPanel::new();
        for n in ["parse::tests::a", "parse::tests::b"] {
            panel.apply_case(crate::testing::model::TestCase {
                name: n.into(),
                status: TestStatus::Passed,
            });
        }
        let area = Rect::new(0, 0, 40, 10);
        let row_text = |buf: &Buffer, y: u16| -> String {
            (0..area.width).map(|x| buf[(x, y)].symbol()).collect()
        };
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let cover = area.width - 5;
        let body = panel.first_row_y;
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
        assert!(
            !row_text(&buf, body).contains('%'),
            "no report, no percentage"
        );

        panel.on_coverage(Ok(crate::testing::coverage::Coverage::from_lcov(
            "SF:src/parse.rs\nDA:1,1\nDA:2,1\nDA:3,0\nDA:4,1\nend_of_record\n",
            std::path::Path::new("/w"),
        )));
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let header = row_text(&buf, body);
        let cells: String = (cover - 4..cover)
            .map(|x| buf[(x, body)].symbol())
            .collect();
        assert_eq!(cells, "75% ", "right-aligned against the glyph: {header:?}");
        assert!(header.contains("parse::tests"), "{header:?}");
    }

    /// #845: a discovery whose lister exited nonzero with nothing listed
    /// looked exactly like a project with no tests: an empty tree under the
    /// "Run All Tests (Enter)" kickoff. It must say "Discovery failed" and
    /// point at the runner's output, and a click there must be findable.
    /// Neither a failed nor a working discovery is a run's verdict.
    #[test]
    fn a_failed_discovery_says_so_and_points_at_the_runner_output() {
        let area = Rect::new(0, 0, 32, 10);
        let row = |buf: &Buffer, y: u16| -> String {
            (0..area.width).map(|x| buf[(x, y)].symbol()).collect()
        };
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Discovering);
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(
            row(&buf, 2).contains("Discovery failed"),
            "{:?}",
            row(&buf, 2)
        );
        assert!(
            row(&buf, 3).contains("see OUTPUT › Test Runner"),
            "{:?}",
            row(&buf, 3)
        );
        let hint = p.last_output_hint;
        assert_eq!(
            (hint.x, hint.y),
            (2, 3),
            "the hint is clickable where drawn"
        );
        assert_eq!(hint.width, 24);
        assert!(!p.take_failed_run(), "a failed listing is not a red run");
        assert_eq!(p.take_finished(), Some(None), "nor a run's verdict");

        // With some tests listed, the tally carries the marker instead.
        p.on_busy_started(Activity::Discovering);
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::NotRun,
        });
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(
            row(&buf, 2).contains("discovery failed"),
            "{:?}",
            row(&buf, 2)
        );
        assert!(p.last_output_hint.width > 0);
        assert_eq!(p.first_row_y, 4, "the tree starts below the hint");

        // A listing that works: no marker, no hint, and still no verdict.
        p.on_busy_started(Activity::Discovering);
        p.on_finished(Some(true));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(row(&buf, 2).contains("Run All Tests (Enter)"));
        assert_eq!(p.last_output_hint, Rect::default());
        assert_eq!(p.take_finished(), Some(None));

        // A run that dies unexplained gets the same pointer.
        p.on_busy_started(Activity::Running);
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert!(row(&buf, 2).contains("Run failed"), "{:?}", row(&buf, 2));
        assert!(row(&buf, 3).contains("see OUTPUT › Test Runner"));
        // ...but not while the next one is in flight.
        p.start_single("m::a");
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        assert_eq!(p.last_output_hint, Rect::default());
    }

    /// #856: the status-bar line a finished run leaves is built from what
    /// that run alone reported, never from older results still in the tree.
    #[test]
    fn the_run_outcome_counts_only_what_this_run_reported() {
        let case = |name: &str, status| TestCase {
            name: name.into(),
            status,
        };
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

        // A run that died before reporting anything (a build failure).
        p.start_single("m::a");
        p.on_finished(Some(false));
        assert_eq!(
            p.run_outcome("a", false, 9.0),
            "Run failed — see OUTPUT › Test Runner"
        );
        // One that matched nothing, and said so by exiting 0.
        p.start_single("m::gone");
        p.on_finished(Some(true));
        assert_eq!(
            p.run_outcome("gone", true, 0.1),
            "gone: no test ran (0.1 s)"
        );
    }

    /// #1547: a finished run as screen reader mode says it: the counts,
    /// then the first failure of this run only.
    #[test]
    fn a_finished_run_is_spoken_with_its_first_failure() {
        let case = |name: &str, status| TestCase {
            name: name.to_string(),
            status,
        };
        let mut p = TestingPanel::new();
        p.start_filter("m::");
        for (name, status) in [
            ("m::a", TestStatus::Passed),
            ("m::b", TestStatus::Failed),
            ("m::c", TestStatus::Failed),
            ("m::d", TestStatus::Skipped),
        ] {
            p.apply_case(case(name, status));
        }
        p.on_finished(Some(false));
        assert_eq!(
            p.spoken_outcome(false),
            "Tests finished: 2 failed, 1 passed, 1 skipped. First failure: m::b"
        );
        // A green rerun of one test: the old failures are not its news.
        p.start_single("m::a");
        p.apply_case(case("m::a", TestStatus::Passed));
        p.on_finished(Some(true));
        assert_eq!(p.spoken_outcome(true), "Tests finished: 1 passed");
        assert_eq!(p.run_first_failure(), None);
        p.start_single("m::a");
        p.on_finished(Some(false));
        assert_eq!(
            p.spoken_outcome(false),
            "Test run failed, see OUTPUT, Test Runner"
        );
        // A red rerun of a later test names that test, not the older
        // failure (m::b) still sorted ahead of it in the tree.
        p.start_single("m::z");
        p.apply_case(case("m::z", TestStatus::Failed));
        p.on_finished(Some(false));
        assert_eq!(p.run_first_failure().as_deref(), Some("m::z"));
        assert_eq!(
            p.spoken_outcome(false),
            "Tests finished: 1 failed. First failure: m::z"
        );
    }

    /// #845 guard: a red run whose failure is a row in the tree explains
    /// itself, so it gets no "see OUTPUT" pointer and the tree keeps the
    /// row under the summary. Only an unexplained failure points away.
    #[test]
    fn a_red_run_with_its_failure_in_the_tree_gets_no_output_pointer() {
        let area = Rect::new(0, 0, 32, 10);
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Running);
        p.apply_case(TestCase {
            name: "m::a".into(),
            status: TestStatus::Failed,
        });
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        let screen: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(!p.failed_unexplained());
        assert!(!screen.contains("OUTPUT"), "{screen:?}");
        assert_eq!(p.last_output_hint, Rect::default());
        assert_eq!(p.first_row_y, 3, "the tree starts under the summary");
        assert!(p.take_failed_run(), "it is still a red run");
    }

    /// #845 guard: in a panel too narrow for the whole pointer, the text and
    /// its click area are clipped together, short of the watch glyphs, so a
    /// click on the header's glyphs never lands on it.
    #[test]
    fn a_narrow_panel_clips_the_output_pointer_and_its_click_area_together() {
        let area = Rect::new(0, 0, 16, 8);
        let mut p = TestingPanel::new();
        p.on_busy_started(Activity::Discovering);
        p.on_finished(Some(false));
        let mut buf = Buffer::empty(area);
        p.draw(&ViewCx::default(), area, &mut buf);
        let hint = p.last_output_hint;
        let drawn: String = (hint.x..hint.x + hint.width)
            .map(|x| buf[(x, hint.y)].symbol())
            .collect();
        assert_eq!(drawn, "see OUTPUT");
        assert!(hint.x + hint.width < p.last_watch_all.x, "{hint:?}");
        assert_eq!(buf[(hint.x + hint.width, hint.y)].symbol(), " ");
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
}
