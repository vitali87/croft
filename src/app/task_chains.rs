//! Execution of a tasks.json dependency graph. Prepare all commands from
//! one editor snapshot, then start ready nodes in their own task panes.

use super::*;
use crate::app::debugger::PreLaunchWait;
use crate::tasks::Task;
use std::time::Instant;

/// Launch to resume only after the requested task and its prerequisites
/// have succeeded. Shared by individual and compound configurations.
pub(super) struct PendingChainLaunch {
    pub(super) step: PendingLaunchStep,
    pub(super) what: &'static str,
    pub(super) starts: &'static str,
}

enum State {
    Pending,
    Waiting {
        pane: u64,
        started: Instant,
        watch: bool,
    },
    Done,
}

struct Node {
    task: Task,
    command: String,
    cwd: Option<PathBuf>,
    deps: Vec<usize>,
    state: State,
}

pub(super) struct PendingTaskChain {
    folder: PathBuf,
    nodes: Vec<Node>,
    pub(super) launch: Option<PendingChainLaunch>,
}

impl PendingTaskChain {
    fn root(&self) -> &Task {
        &self.nodes.last().expect("plan includes its root").task
    }

    /// Check only completions from the matching pane and command. A
    /// background watcher completes after its first clean build.
    fn settle(
        &mut self,
        finished: &[(u64, String, Option<i32>)],
        watches: &[(u64, usize)],
        exited: &[(u64, Option<i32>)],
        terminals: &[crate::widgets::terminal::PtyTerminal],
    ) -> Result<bool, String> {
        let mut changed = false;
        for node in &mut self.nodes {
            let State::Waiting {
                pane,
                started,
                watch,
            } = node.state
            else {
                continue;
            };
            let failed = |reason: &str| format!("dependency “{}” {reason}", node.task.label);
            if watch && let Some((_, errors)) = watches.iter().find(|(p, _)| *p == pane) {
                if *errors != 0 {
                    let suffix = if *errors == 1 { "" } else { "s" };
                    return Err(failed(&format!("reported {errors} build error{suffix}")));
                }
            } else if let Some(code) = finished
                .iter()
                .find(|(p, cmd, _)| finished_settles_pending(*p, cmd, pane, &node.command))
                .map(|(_, _, exit)| *exit)
                .or_else(|| {
                    exited
                        .iter()
                        .find(|(p, _)| *p == pane)
                        .map(|(_, code)| *code)
                })
            {
                if code != Some(0) {
                    let code = code.map_or_else(|| String::from("?"), |c| c.to_string());
                    return Err(failed(&format!("exited {code}")));
                }
                if watch {
                    return Err(failed("exited before reporting its first build"));
                }
            } else {
                let term = terminals.iter().find(|t| t.uid() == pane);
                if let Some(reason) = pending_abort_reason(
                    term.is_some(),
                    term.is_some_and(|t| t.foreground_is_shell()),
                    started.elapsed(),
                ) {
                    return Err(failed(reason));
                }
                continue;
            }
            node.state = State::Done;
            changed = true;
        }
        Ok(changed)
    }
}

impl App {
    /// A launch or direct task uses the same plan. Validate every node
    /// before starting any command, including hidden prerequisites.
    pub(super) fn start_task_chain_in(
        &mut self,
        task: Task,
        folder: PathBuf,
        launch: Option<PendingChainLaunch>,
    ) -> Option<u64> {
        let tasks = if task.depends_on().is_empty() {
            Vec::new()
        } else {
            crate::tasks::discover_tasks(&folder)
        };
        let ctx = self.subst_ctx(
            folder.clone(),
            task.vscode
                .as_ref()
                .map(|v| v.answers.clone())
                .unwrap_or_default(),
        );
        let mut prepare = || -> Result<Option<Vec<Node>>, String> {
            let plan = crate::tasks::resolve_execution_plan(task.clone(), &tasks)?;
            // Launch configurations have already asked for their combined
            // inputs. A direct task asks once for the entire graph here.
            if launch.is_none() {
                let (refs, defs) = crate::tasks::plan_input_refs(&plan);
                if !refs.is_empty()
                    && !self.ask_inputs(
                        &refs,
                        &defs,
                        &ctx.inputs,
                        InputThen::Task(Box::new(task.clone()), folder.clone()),
                    )?
                {
                    return Ok(None);
                }
            }
            let mut nodes = Vec::with_capacity(plan.len());
            for item in plan {
                let t = item.task;
                if t.label != task.label && PreLaunchWait::of(&t) == PreLaunchWait::Untracked {
                    return Err(format!(
                        "background dependency “{}” needs a problem matcher that signals when it is ready",
                        t.label
                    ));
                }
                let command = t.command_line(&ctx).map_err(|e| {
                    if t.label == task.label {
                        e
                    } else {
                        format!("dependency “{}” {e}", t.label)
                    }
                })?;
                nodes.push(Node {
                    cwd: t.resolved_cwd(&ctx),
                    task: t,
                    command,
                    deps: item.deps,
                    state: State::Pending,
                });
            }
            Ok(Some(nodes))
        };
        let nodes = match prepare() {
            Ok(None) => return None,
            Ok(Some(nodes)) => nodes,
            Err(e) => {
                let message = format!("Task “{}” not run: {e}", task.label);
                if launch.is_some() {
                    self.debug_error(message);
                } else {
                    self.status = message;
                }
                return None;
            }
        };
        // An explicit rerun supersedes an earlier wait for the same task.
        self.pending_task_chains.retain(|c| {
            (c.folder != folder || c.root().label != task.label)
                && (launch.is_none() || c.launch.is_none())
        });
        self.last_task = Some(task);
        self.last_task_root = folder.clone();
        self.advance_task_chain(PendingTaskChain {
            folder,
            nodes,
            launch,
        })
    }

    /// Parents follow their prerequisites in the plan. One pass starts
    /// every independent branch and skips dependents still waiting.
    fn advance_task_chain(&mut self, mut chain: PendingTaskChain) -> Option<u64> {
        let mut first = None;
        let last = chain.nodes.len() - 1;
        for i in 0..=last {
            let node = &chain.nodes[i];
            if !matches!(node.state, State::Pending)
                || !node
                    .deps
                    .iter()
                    .all(|&idx| matches!(chain.nodes[idx].state, State::Done))
            {
                continue;
            }
            if node.task.is_compound_only() {
                chain.nodes[i].state = State::Done;
                continue;
            }
            let dependency_of = (i != last).then(|| chain.root().label.as_str());
            let Some(pane) = self.run_single_task_in(
                &node.task,
                &chain.folder,
                &node.command,
                node.cwd.as_deref(),
                dependency_of,
            ) else {
                if chain.launch.is_some() {
                    self.debug_error(self.status.clone());
                }
                return first;
            };
            if i == last {
                if let Some(launch) = chain.launch {
                    self.park_started_launch(&node.task, pane, node.command.clone(), launch);
                }
                return Some(pane);
            }
            first.get_or_insert(pane);
            chain.nodes[i].state = State::Waiting {
                pane,
                started: Instant::now(),
                watch: PreLaunchWait::of(&node.task) == PreLaunchWait::FirstBuild,
            };
        }
        if matches!(chain.nodes[last].state, State::Done) {
            // A compound with no command of its own has no pane to wait on.
            if let Some(launch) = chain.launch {
                self.resume_pending_launch(Some(0), launch.step);
            } else {
                self.status = format!("{} finished", chain.root().label);
            }
        } else {
            self.pending_task_chains.push(chain);
        }
        first
    }

    pub(super) fn pending_task_chains_hold_pane(&self, pane: u64) -> bool {
        self.pending_task_chains.iter().any(|c| {
            c.nodes
                .iter()
                .any(|n| matches!(n.state, State::Waiting { pane: p, .. } if p == pane))
        })
    }

    /// Drain this tick's completions before starting further tasks. A
    /// newly opened pane must never consume an earlier command's mark.
    pub(super) fn settle_task_chains(
        &mut self,
        finished: &[(u64, String, Option<i32>)],
        watches: &[(u64, usize)],
        exited: &[(u64, Option<i32>)],
    ) -> bool {
        // A resumed debugger can replace another pending task. Detach all
        // settled chains before invoking it so no saved index can go stale.
        let mut ready = Vec::new();
        for i in (0..self.pending_task_chains.len()).rev() {
            let result =
                self.pending_task_chains[i].settle(finished, watches, exited, &self.terminals);
            if matches!(result, Ok(false)) {
                continue;
            }
            ready.push((self.pending_task_chains.remove(i), result));
        }
        let changed = !ready.is_empty();
        for (chain, result) in ready.into_iter().rev() {
            if let Err(reason) = result {
                let what = chain.launch.as_ref().map_or("Task", |l| l.what);
                let message = format!("{what} “{}” stopped: {reason}", chain.root().label);
                if chain.launch.is_some() {
                    self.debug_error(message);
                } else {
                    self.status = message;
                }
            } else {
                self.advance_task_chain(chain);
            }
        }
        changed
    }
}
