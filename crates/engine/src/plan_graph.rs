//! The authored plan graph a `register_plan` run carries — the phase→task
//! structure with per-task `agent`/`model`/`spec_ref` + lifecycle state.
//!
//! This is the PURE core of the phase-1 automated-run planner→executor bridge
//! (design/automated-run.md, AR-2): the daemon stores this graph as jsonb on
//! `activity.runs.plan_graph`. [`set_task_state`] is the write-back
//! `update_task_status` applies. No DB, no clock, no env — unit-testable.

use dojo_protocol::runs::StepState;
use serde::{Deserialize, Serialize};

/// The authored plan: an ordered list of phases, each an ordered list of tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanGraph {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default)]
    pub phases: Vec<PlanPhase>,
}

/// One phase — a titled group of tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanPhase {
    pub title: String,
    /// Authoring order within the graph (TG5 projection, #115): phases
    /// project in `seq` order; 0/unset falls back to authored position.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seq: i64,
    #[serde(default)]
    pub tasks: Vec<PlanTask>,
}

/// One task node — the unit of work an executor dispatches. `agent`/`model`/
/// `spec_ref` are plan-authored labels; `state` is the lifecycle (defaults to
/// `pending` on authoring). `deps` are task ids this task waits on (the executor
/// derives the ready set from them).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanTask {
    pub id: String,
    pub title: String,
    /// Authoring order within its phase (TG5 projection, #115): tasks
    /// project in `seq` order; 0/unset falls back to authored position.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_ref: Option<String>,
    /// One-line, diff-free phone summary (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default = "default_pending")]
    pub state: StepState,
    #[serde(default)]
    pub deps: Vec<String>,
    /// Definition of done (#106): observable acceptance criteria that
    /// must ALL be verified before this task may be marked `Done`.
    /// Empty = no gate (pre-DoD graphs keep working unchanged).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// Criteria already verified — a subset of `acceptance_criteria`,
    /// recorded by [`verify_task_criterion`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_criteria: Vec<String>,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

fn default_pending() -> StepState {
    StepState::Pending
}

impl PlanGraph {
    /// Total task count across all phases.
    pub fn task_count(&self) -> usize {
        self.phases.iter().map(|p| p.tasks.len()).sum()
    }

    /// Whether a task id exists in the graph — the validity check
    /// `update_task_status` uses before a state write-back.
    pub fn has_task(&self, task_id: &str) -> bool {
        self.phases.iter().any(|p| p.tasks.iter().any(|t| t.id == task_id))
    }
}

/// One projected node (TG5, #115): a phase header or a task, in
/// projection order with its display label.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectionEntry {
    pub label: String,
    pub phase_title: String,
    pub phase_seq: i64,
    pub task_id: Option<String>,
    pub task_title: Option<String>,
    pub task_seq: Option<i64>,
    pub state: Option<StepState>,
}

impl PlanGraph {
    /// Project the graph (TG5): phases in `seq` order (authored
    /// position breaks ties / unset seqs), then their tasks in `seq`
    /// order the same way. Each phase emits a header entry followed by
    /// its task entries; labels name the phase (and task) titles.
    pub fn projection(&self) -> Vec<ProjectionEntry> {
        let mut phases: Vec<(usize, &PlanPhase)> = self.phases.iter().enumerate().collect();
        phases.sort_by_key(|(idx, p)| (p.seq, *idx));
        let mut out = Vec::new();
        for (_, phase) in phases {
            out.push(ProjectionEntry {
                label: phase.title.clone(),
                phase_title: phase.title.clone(),
                phase_seq: phase.seq,
                task_id: None,
                task_title: None,
                task_seq: None,
                state: None,
            });
            let mut tasks: Vec<(usize, &PlanTask)> = phase.tasks.iter().enumerate().collect();
            tasks.sort_by_key(|(idx, t)| (t.seq, *idx));
            for (_, task) in tasks {
                out.push(ProjectionEntry {
                    label: format!("{} / {}", phase.title, task.title),
                    phase_title: phase.title.clone(),
                    phase_seq: phase.seq,
                    task_id: Some(task.id.clone()),
                    task_title: Some(task.title.clone()),
                    task_seq: Some(task.seq),
                    state: Some(task.state),
                });
            }
        }
        out
    }

    /// The next task to work on (TG5 `get_ticket` block): the first
    /// task in projection order that is not Done/Skipped and whose
    /// dependencies are all Done or Skipped.
    pub fn next_task(&self) -> Option<&PlanTask> {
        let state_of = |id: &str| -> Option<StepState> {
            self.phases.iter().flat_map(|p| p.tasks.iter()).find(|t| t.id == id).map(|t| t.state)
        };
        let order: Vec<&PlanTask> = self
            .projection()
            .iter()
            .filter_map(|e| e.task_id.as_deref())
            .filter_map(|id| self.phases.iter().flat_map(|p| p.tasks.iter()).find(|t| t.id == id))
            .collect();
        order.into_iter().find(|task| {
            !matches!(task.state, StepState::Done | StepState::Skipped)
                && task.deps.iter().all(|d| {
                    matches!(state_of(d), Some(StepState::Done) | Some(StepState::Skipped))
                })
        })
    }
}

/// Set a task's state in place. Returns `true` if the task id was found (and
/// updated), `false` otherwise — the caller turns `false` into a 404 rather than
/// silently writing back an unchanged graph.
/// Whether this task's definition of done is met: every declared
/// acceptance criterion verified (vacuously true when none declared).
pub fn can_mark_done(task: &PlanTask) -> bool {
    task.acceptance_criteria.iter().all(|c| task.verified_criteria.contains(c))
}

/// Record one acceptance criterion as verified. Returns `true` iff the
/// task exists AND the criterion is one it declared (idempotent:
/// re-verifying an already-verified criterion still returns `true`).
pub fn verify_task_criterion(graph: &mut PlanGraph, task_id: &str, criterion: &str) -> bool {
    for phase in &mut graph.phases {
        for task in &mut phase.tasks {
            if task.id == task_id {
                if !task.acceptance_criteria.iter().any(|c| c == criterion) {
                    return false;
                }
                if !task.verified_criteria.iter().any(|c| c == criterion) {
                    task.verified_criteria.push(criterion.to_string());
                }
                return true;
            }
        }
    }
    false
}

pub fn set_task_state(graph: &mut PlanGraph, task_id: &str, state: StepState) -> bool {
    for phase in &mut graph.phases {
        for task in &mut phase.tasks {
            if task.id == task_id {
                // Definition of done (#106): a task whose criteria are
                // not all verified cannot be marked Done. The caller
                // distinguishes refusal from not-found via
                // [`can_mark_done`] when it needs to say why.
                if state == StepState::Done && !can_mark_done(task) {
                    return false;
                }
                task.state = state;
                return true;
            }
        }
    }
    false
}

/// Progress rollup over TASK nodes (not phase segments): `(done, total)` where a
/// task counts done in a terminal state (`Done`/`Skipped`). Phase-1 uses this for
/// the run's `progress_done`/`progress_total` so the phone shows task-level
/// completion, not phase count.
/// The run's primary agent: the first task agent in phase/task order.
/// Stored on `activity.runs.assistant` at `register_plan` and published to
/// the run header. `None` when no task names one (ad-hoc runs stay NULL,
/// never a default).
pub fn primary_agent(graph: &PlanGraph) -> Option<String> {
    graph
        .phases
        .iter()
        .flat_map(|p| p.tasks.iter())
        .filter_map(|t| t.agent.as_deref())
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .next()
}

pub fn task_progress(graph: &PlanGraph) -> (i32, i32) {
    let mut done = 0i32;
    let mut total = 0i32;
    for phase in &graph.phases {
        for task in &phase.tasks {
            total += 1;
            if matches!(task.state, StepState::Done | StepState::Skipped) {
                done += 1;
            }
        }
    }
    (done, total)
}

/// A phase's rolled-up state from its tasks' states.
///
/// Precedence: `Failed` dominates, then `Blocked`, then `NeedsReview`,
/// then `Active`, then `Pending`; a phase whose tasks are all terminal
/// is `Done` (unless every task skipped). An empty phase is `Pending` —
/// authored, not yet begun. Failure and block dominate because they are
/// the states a human must act on; progress states never mask them.
pub fn phase_state_rollup(phase: &PlanPhase) -> StepState {
    let states: Vec<StepState> = phase.tasks.iter().map(|t| t.state).collect();
    for dominant in [
        StepState::Failed,
        StepState::Blocked,
        StepState::NeedsReview,
        StepState::Active,
        StepState::Pending,
    ] {
        if states.contains(&dominant) {
            return dominant;
        }
    }
    if !states.is_empty() && states.iter().all(|s| *s == StepState::Skipped) {
        return StepState::Skipped;
    }
    if states.is_empty() {
        return StepState::Pending;
    }
    StepState::Done
}

/// Validate graph integrity before registration (AR-2 depth gate + trust
/// boundary): task ids are non-empty and unique, every `dep` references a real
/// task (no dangling refs, no self-dep), and the dependency edges form a DAG
/// (no cycles). Returns the first problem found, so `register_plan` turns it into
/// a clean 400 instead of persisting a broken graph an executor can't schedule.
pub fn validate(graph: &PlanGraph) -> Result<(), String> {
    use std::collections::HashMap;

    // 1. Non-empty, unique task ids. `indeg` doubles as the id set + the Kahn's
    //    in-degree counter (number of a task's own deps).
    let mut indeg: HashMap<&str, usize> = HashMap::new();
    for phase in &graph.phases {
        for task in &phase.tasks {
            if task.id.trim().is_empty() {
                return Err("a task has an empty id".into());
            }
            if indeg.insert(task.id.as_str(), 0).is_some() {
                return Err(format!("duplicate task id: {}", task.id));
            }
        }
    }

    // 2. Deps resolve (no dangling, no self-dep); build the dependents index and
    //    per-task in-degrees for the cycle check.
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for phase in &graph.phases {
        for task in &phase.tasks {
            for dep in &task.deps {
                if dep == &task.id {
                    return Err(format!("task {} depends on itself", task.id));
                }
                if !indeg.contains_key(dep.as_str()) {
                    return Err(format!("task {} depends on unknown task {}", task.id, dep));
                }
                *indeg.get_mut(task.id.as_str()).expect("id present") += 1;
                dependents.entry(dep.as_str()).or_default().push(task.id.as_str());
            }
        }
    }

    // 3. DAG check (Kahn's): start from tasks with no deps, and each time a task
    //    is settled, relax the tasks that depend on it. If any task never reaches
    //    in-degree 0, its deps form a cycle.
    let mut queue: Vec<&str> = indeg.iter().filter(|&(_, &d)| d == 0).map(|(&k, _)| k).collect();
    let mut processed = 0usize;
    while let Some(node) = queue.pop() {
        processed += 1;
        if let Some(deps) = dependents.get(node) {
            for &t in deps {
                let e = indeg.get_mut(t).expect("dependent present");
                *e -= 1;
                if *e == 0 {
                    queue.push(t);
                }
            }
        }
    }
    if processed != indeg.len() {
        return Err("dependency cycle detected".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn primary_agent_is_first_task_agent_in_phase_order() {
        let graph: PlanGraph = serde_json::from_value(json!({
            "phases": [
                { "title": "P1", "tasks": [
                    { "id": "t1", "title": "no agent" },
                    { "id": "t2", "title": "has agent", "agent": "general-purpose" },
                ]},
                { "title": "P2", "tasks": [
                    { "id": "t3", "title": "later", "agent": "other" },
                ]},
            ]
        }))
        .unwrap();
        assert_eq!(primary_agent(&graph).as_deref(), Some("general-purpose"));
    }

    #[test]
    fn primary_agent_is_none_when_no_task_names_one() {
        let graph: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P1", "tasks": [{ "id": "t1", "title": "bare" }] }]
        }))
        .unwrap();
        assert_eq!(primary_agent(&graph), None);
    }

    fn sample() -> PlanGraph {
        serde_json::from_value(json!({
            "goal": "ship register_plan",
            "phases": [
                { "title": "Schema", "tasks": [
                    { "id": "t1", "title": "add columns", "agent": "general-purpose", "model": "sonnet", "spec_ref": "docs/plan/x/tasks/t1.md", "state": "done" },
                    { "id": "t2", "title": "wire type", "model": "haiku" }
                ]},
                { "title": "Daemon", "tasks": [
                    { "id": "t3", "title": "register_plan", "agent": "general-purpose", "model": "opus", "deps": ["t1", "t2"] }
                ]}
            ]
        })).unwrap()
    }

    #[test]
    fn deserializes_with_pending_default_and_counts() {
        let g = sample();
        assert_eq!(g.task_count(), 3);
        assert!(g.has_task("t2"));
        assert!(!g.has_task("nope"));
        // t2 authored without a state → defaults to pending.
        assert_eq!(g.phases[0].tasks[1].state, StepState::Pending);
        assert_eq!(g.phases[0].tasks[0].state, StepState::Done);
        assert_eq!(g.phases[1].tasks[0].deps, vec!["t1", "t2"]);
    }

    #[test]
    fn set_task_state_finds_and_updates_or_reports_missing() {
        let mut g = sample();
        assert!(set_task_state(&mut g, "t3", StepState::Active));
        assert_eq!(g.phases[1].tasks[0].state, StepState::Active);
        // Unknown id → false, graph unchanged.
        assert!(!set_task_state(&mut g, "ghost", StepState::Done));
    }

    #[test]
    fn task_progress_counts_terminal_over_total() {
        let mut g = sample();
        assert_eq!(task_progress(&g), (1, 3), "t1 done of 3");
        set_task_state(&mut g, "t2", StepState::Skipped);
        set_task_state(&mut g, "t3", StepState::Done);
        assert_eq!(task_progress(&g), (3, 3), "all terminal");
    }

    #[test]
    fn round_trips_through_json_with_state() {
        let g = sample();
        let js = serde_json::to_string(&g).unwrap();
        let back: PlanGraph = serde_json::from_str(&js).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn validate_accepts_a_dag() {
        assert!(validate(&sample()).is_ok(), "the sample graph is a valid DAG");
    }

    #[test]
    fn validate_rejects_duplicate_ids() {
        let g: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P", "tasks": [
                { "id": "t1", "title": "a" }, { "id": "t1", "title": "b" }
            ]}]
        }))
        .unwrap();
        assert!(validate(&g).unwrap_err().contains("duplicate"));
    }

    #[test]
    fn validate_rejects_dangling_and_self_deps() {
        let dangling: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P", "tasks": [
                { "id": "t1", "title": "a", "deps": ["ghost"] }
            ]}]
        }))
        .unwrap();
        assert!(validate(&dangling).unwrap_err().contains("unknown task"));
        let selfdep: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P", "tasks": [
                { "id": "t1", "title": "a", "deps": ["t1"] }
            ]}]
        }))
        .unwrap();
        assert!(validate(&selfdep).unwrap_err().contains("itself"));
    }

    #[test]
    fn validate_rejects_a_cycle() {
        let g: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P", "tasks": [
                { "id": "t1", "title": "a", "deps": ["t2"] },
                { "id": "t2", "title": "b", "deps": ["t1"] }
            ]}]
        }))
        .unwrap();
        assert!(validate(&g).unwrap_err().contains("cycle"));
    }
    fn graph_with_states(states: &[StepState]) -> PlanGraph {
        let tasks: Vec<PlanTask> = states
            .iter()
            .enumerate()
            .map(|(i, s)| PlanTask {
                id: format!("t{i}"),
                title: format!("task {i}"),
                seq: 0,
                agent: None,
                model: None,
                spec_ref: None,
                summary: None,
                state: *s,
                deps: vec![],
                acceptance_criteria: vec![],
                verified_criteria: vec![],
            })
            .collect();
        PlanGraph { goal: None, phases: vec![PlanPhase { title: "P".into(), seq: 0, tasks }] }
    }

    #[test]
    fn phase_state_rolls_up_from_tasks() {
        let g = graph_with_states(&[StepState::Done, StepState::Active]);
        assert_eq!(phase_state_rollup(&g.phases[0]), StepState::Active);
        let g = graph_with_states(&[StepState::Done, StepState::Done]);
        assert_eq!(phase_state_rollup(&g.phases[0]), StepState::Done);
        let g = graph_with_states(&[]);
        assert_eq!(
            phase_state_rollup(&g.phases[0]),
            StepState::Pending,
            "empty phase is authored-pending"
        );
    }

    #[test]
    fn phase_state_rolls_up_from_its_tasks() {
        let g = graph_with_states(&[StepState::Done, StepState::Failed, StepState::Pending]);
        assert_eq!(phase_state_rollup(&g.phases[0]), StepState::Failed);
        let g = graph_with_states(&[StepState::Done, StepState::Blocked]);
        assert_eq!(phase_state_rollup(&g.phases[0]), StepState::Blocked);
    }

    #[test]
    fn failure_and_block_dominate_the_rollup() {
        let g = graph_with_states(&[
            StepState::Active,
            StepState::Blocked,
            StepState::Failed,
            StepState::NeedsReview,
        ]);
        assert_eq!(phase_state_rollup(&g.phases[0]), StepState::Failed, "failed dominates blocked");
        let g = graph_with_states(&[StepState::Active, StepState::Blocked, StepState::NeedsReview]);
        assert_eq!(phase_state_rollup(&g.phases[0]), StepState::Blocked, "then blocked dominates");
        let all_skipped = graph_with_states(&[StepState::Skipped, StepState::Skipped]);
        assert_eq!(phase_state_rollup(&all_skipped.phases[0]), StepState::Skipped);
    }
    #[test]
    fn each_task_has_a_definition_of_done_that_must_be_met() {
        let mut g: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P", "tasks": [
                { "id": "t1", "title": "ship it",
                  "acceptance_criteria": ["tests green", "docs updated"] }
            ]}]
        }))
        .unwrap();
        // Done refused while criteria unverified; state untouched.
        assert!(!set_task_state(&mut g, "t1", StepState::Done));
        assert_eq!(g.phases[0].tasks[0].state, StepState::Pending);
        // Non-Done transitions are not DoD-gated.
        assert!(set_task_state(&mut g, "t1", StepState::Active));
        // Verify one of two: still refused.
        assert!(verify_task_criterion(&mut g, "t1", "tests green"));
        assert!(!set_task_state(&mut g, "t1", StepState::Done));
        // Verify the last: Done lands.
        assert!(verify_task_criterion(&mut g, "t1", "docs updated"));
        assert!(set_task_state(&mut g, "t1", StepState::Done));
        assert_eq!(g.phases[0].tasks[0].state, StepState::Done);
    }

    #[test]
    fn verify_task_criterion_rejects_undeclared_or_unknown() {
        let mut g: PlanGraph = serde_json::from_value(json!({
            "phases": [{ "title": "P", "tasks": [
                { "id": "t1", "title": "x", "acceptance_criteria": ["a"] }
            ]}]
        }))
        .unwrap();
        assert!(!verify_task_criterion(&mut g, "t1", "not declared"));
        assert!(!verify_task_criterion(&mut g, "ghost", "a"));
        assert!(verify_task_criterion(&mut g, "t1", "a"));
        assert!(verify_task_criterion(&mut g, "t1", "a"), "idempotent re-verify");
        assert_eq!(g.phases[0].tasks[0].verified_criteria, ["a"]);
    }

    #[test]
    fn done_allowed_when_no_criteria_declared() {
        // Back-compat: pre-DoD graphs (no criteria) mark Done freely.
        let mut g = sample();
        assert!(set_task_state(&mut g, "t2", StepState::Done));
    }
    #[test]
    fn the_projection_orders_phases_then_tasks_by_parent_seq_and_labels() {
        // TG5 / planner.feature: phases project in seq order, tasks
        // within their phase likewise; authored position breaks ties
        // and unset seqs; labels name phase and task.
        let g: PlanGraph = serde_json::from_value(serde_json::json!({
            "phases": [
                {"title": "Second", "seq": 2, "tasks": [
                    {"id": "b", "title": "Beta", "seq": 20},
                    {"id": "a", "title": "Alpha", "seq": 10}
                ]},
                {"title": "First", "seq": 1, "tasks": [
                    {"id": "c", "title": "Gamma"}
                ]}
            ]
        }))
        .unwrap();
        let labels: Vec<String> = g.projection().iter().map(|e| e.label.clone()).collect();
        assert_eq!(labels, ["First", "First / Gamma", "Second", "Second / Alpha", "Second / Beta"]);
        // Back-compat: a graph without seqs projects in authored order.
        let plain: PlanGraph = serde_json::from_value(serde_json::json!({
            "phases": [{"title": "P", "tasks": [{"id": "x", "title": "X"}, {"id": "y", "title": "Y"}]}]
        }))
        .unwrap();
        let labels: Vec<String> = plain.projection().iter().map(|e| e.label.clone()).collect();
        assert_eq!(labels, ["P", "P / X", "P / Y"]);
    }

    #[test]
    fn next_task_is_the_first_ready_in_projection_order() {
        // TG5 get_ticket block: skips Done/Skipped and tasks whose
        // deps are not all Done/Skipped; seq order decides among ready.
        let mut g: PlanGraph = serde_json::from_value(serde_json::json!({
            "phases": [{"title": "P", "tasks": [
                {"id": "t1", "title": "One", "seq": 1},
                {"id": "t2", "title": "Two", "seq": 2, "deps": ["t1"]},
                {"id": "t3", "title": "Three", "seq": 3}
            ]}]
        }))
        .unwrap();
        assert_eq!(g.next_task().map(|t| t.id.as_str()), Some("t1"));
        assert!(set_task_state(&mut g, "t1", StepState::Done));
        assert_eq!(
            g.next_task().map(|t| t.id.as_str()),
            Some("t2"),
            "deps done → ready, seq order"
        );
        assert!(set_task_state(&mut g, "t2", StepState::Skipped));
        assert_eq!(g.next_task().map(|t| t.id.as_str()), Some("t3"));
        assert!(set_task_state(&mut g, "t3", StepState::Done));
        assert_eq!(g.next_task(), None);
    }
}
