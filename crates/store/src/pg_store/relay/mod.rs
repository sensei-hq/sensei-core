//! Relay lanes slice 1, item 2 — the daemon store (phase A part 2).
//!
//! Every op the brief names: lane registration and leases, the grouped
//! envelope, reports / reviews / decisions / messages, and the coordinator's
//! plan / assign / merge — plus the person reads behind `relay-api.ts`
//! (`now`, `queue`, the task view). Each state change and its action are
//! written in one transaction (pinned by the atomicity reds).
//!
//! Conventions: `user_id` is an explicit parameter (scoping is testable with
//! two users); lease math takes a fed `now` (tests never read wall time);
//! reads return `serde_json::Value` shaped exactly per `relay-api.ts` (phase B
//! may introduce typed views as long as the JSON pins hold). `todo!()` stubs
//! until phase B — the reds below fail on them, never on setup.

use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use super::PgStore;
use sensei_relay::decision_schema::{validate_values, with_lane_order};
use sensei_relay::envelope::{
    EnvelopeAnswer, EnvelopeAssignment, EnvelopeBrief, EnvelopeMessage, EnvelopeReview,
    EnvelopeTicket, LaneEnvelope, ReviewDirection,
};
use sensei_relay::gate::{GateOutcome, GateSpec};
use sensei_relay::plan::{PlanSpec, parse_plan, topo_order, validate_plan};
use sensei_relay::{
    Caller, DISK_FLOOR_GB, DepsStatus, LANE_LEASE_TTL_SECS, NUDGE_AFTER_SECS, REOFFER_GRACE_SECS,
    RESOURCE_LEASE_TTL_SECS, REVIEW_CLAIM_GRACE_SECS, RegisterMode, RelayActionKind, RelayError,
    RelayFindingSeverity, RelayFloors, RelayGuidance, RelayItemKind, RelayLeaseState,
    RelayLimitScope, RelayRole, RelayStepState, RelaySurface, RelayTaskPhase, RelayTaskState,
    RelayTicketProvider, ReleaseKind, ResourceGrant, ReviewVerdict, SWAP_FLOOR_GB, TaskEvent,
    check_summary_len, decide_resource_grant, guard_markdown, hash_lane_token, register_mode,
    relay_guidance_for, resolve_surface, transition, validate_props,
};
use serde_json::json;

mod backlog;
mod decisions;
pub mod gate;
mod lanes;
mod messages;
mod queue;
mod resources;
mod reviews;
mod rows;
mod runs;
mod sweep;
mod tasks;

// ─── Inputs / outputs ───

/// `POST /api/relay/register`.
#[derive(Debug, Clone)]
pub struct RelayRegisterInput {
    pub role: RelayRole,
    pub family: String,
    pub version: Option<String>,
    pub model: Option<String>,
    pub capabilities: Vec<String>,
    pub repo: Option<String>,
    pub worktree: Option<String>,
    /// Absent for a minting coordinator (Q6) or a contributor joining the
    /// single active crew (#402); names the crew otherwise.
    pub crew_id: Option<Uuid>,
    /// Mint-only fields (Q6): ignored on join.
    pub goal: Option<String>,
    pub repo_key: Option<String>,
    pub workspace_id: Option<Uuid>,
    /// The name the assistant proposed for itself (queue cutover): kept on
    /// the lane and used as its title; the code stays the handle.
    pub suggested_name: Option<String>,
    /// The editor the session runs in, as the session says (#396); none for a
    /// terminal session. Never guessed. The fallback when nothing was detected.
    pub host: Option<String>,
    /// The editor the MCP binary detected (#455). It wins over `host` when the
    /// catalogue knows it as an editor; otherwise it is ignored with a warning.
    pub host_detected: Option<String>,
}

/// The register response. `crew_id` is always present (Q16-REC): minted or
/// joined, the coordinator needs it for the paste line. The raw token is
/// returned once, here — never stored, never returned again. `guidance`
/// (F9) is the versioned join-time contract plus the family override.
#[derive(Debug, Clone)]
pub struct RelayRegisterOutput {
    pub lane_token: String,
    pub lane_id: Uuid,
    pub lane_title: Option<String>,
    /// The lane's codename: the one it offered, else minted (#419).
    pub suggested_name: Option<String>,
    pub crew_id: Uuid,
    pub guidance: RelayGuidance,
}

/// An authenticated lane: what `relay_auth_lane` resolves a token to.
#[derive(Debug, Clone)]
pub struct RelayLaneSession {
    pub user_id: Uuid,
    pub crew_id: Uuid,
    pub role: RelayRole,
}

/// A beat renews the lease and nothing else (F03): a limit pause ends at
/// `resumes_at` by the sweeper, or early by `limit_resume`.
#[derive(Debug, Clone)]
pub struct RelayHeartbeatOutput {
    pub expires_at: DateTime<Utc>,
    /// The lane's lease had lapsed (or was swept): this beat granted a
    /// fresh one, so the lane is live again.
    pub regranted: bool,
}

/// The person's crew close (#419): each released lane, with the task its
/// leaving suspended, if any. Empty when the crew was already closed.
#[derive(Debug, Clone)]
pub struct RelayPersonCloseOutput {
    pub crew_id: Uuid,
    /// False when the crew was closed already (a no-op).
    pub closed_now: bool,
    pub released: Vec<(Uuid, Option<Uuid>)>,
}

/// `POST /api/relay/unregister`: the task the leave interrupted, if the
/// lane held one.
#[derive(Debug, Clone)]
pub struct RelayUnregisterOutput {
    pub interrupted: Option<Uuid>,
}

/// `POST /api/relay/limit_pause`: the lane reports quota exhaustion. The
/// pause is distinct from lease expiry (the lease may be live); the sweep
/// suspends the held task without expiring the lane.
#[derive(Debug, Clone)]
pub struct RelayLimitPauseInput {
    pub scope: RelayLimitScope,
    /// Quota-reset time from the warning; null when unknown (any beat
    /// resumes then).
    pub resumes_at: Option<DateTime<Utc>>,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RelayLimitPauseOutput {
    pub scope: RelayLimitScope,
    pub resumes_at: Option<DateTime<Utc>>,
}

/// `POST /api/relay/reregister`: resume with the checkpoint. No new token —
/// the lane token is minted once, at register.
#[derive(Debug, Clone)]
pub struct RelayReregisterOutput {
    pub lane_id: Uuid,
    pub crew_id: Uuid,
    pub checkpoint: Option<serde_json::Value>,
    pub expires_at: DateTime<Utc>,
    /// Tasks the resume moved from interrupted back to working (F05).
    pub resumed_tasks: Vec<Uuid>,
}

/// `POST /api/relay/tasks/plan` (coordinator): plan an item — or a manual
/// brief — into the pool (a `ready` task). The brief is frozen later, at assign.
#[derive(Debug, Clone)]
pub struct RelayPlanInput {
    pub item_id: Option<Uuid>,
    /// Required when no item (or when the item names no repository — tasks
    /// require `repo_key` where manual items may omit it). F2 contract:
    /// explicit null falls back to the item, else 422s ("a task needs a
    /// repository"); explicit empty always 422s ("repo_key must not be
    /// empty"), even with a repo'd item.
    pub title: Option<String>,
    pub phase: RelayTaskPhase,
    pub repo_key: Option<String>,
    pub workspace_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct RelayPlanOutput {
    pub task_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct RelayTicketInput {
    pub provider: RelayTicketProvider,
    pub key: String,
    pub url: Option<String>,
}

/// `POST /api/relay/tasks/{id}/assign` (coordinator). The hand-off is
/// authoritative at assign time: title/phase/brief/acceptance/paths/deps/
/// resources are (re)set from the request and the brief frozen into the
/// `assigned` action. Re-assigning an approved task to a new phase is the
/// Q11 advance (state → working, new round).
#[derive(Debug, Clone)]
pub struct RelayAssignInput {
    /// The assignee lane (Q13); required — unassigned tasks are `plan`'s.
    pub to_lane: Uuid,
    pub title: String,
    pub phase: RelayTaskPhase,
    pub ticket: Option<RelayTicketInput>,
    pub tags: Vec<String>,
    pub brief_summary: String,
    pub brief_docs: Vec<String>,
    pub acceptance: Vec<String>,
    pub owned_paths: Vec<String>,
    /// Accepted as-is: graphs, not trees (no FK by the model).
    pub deps: Vec<Uuid>,
    /// Accepted as-is; item 3 leases them.
    pub resources: Vec<String>,
    /// Sets the lane's objective (first or later assign; absent = unchanged).
    pub lane_title: Option<String>,
    /// The assign clock: the assignee's lease must be live against it (F5).
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct RelayAssignOutput {
    pub task_id: Uuid,
    pub round: i32,
    pub state: RelayTaskState,
}

/// `POST /api/relay/tasks/{id}/cancel` (coordinator, F3).
#[derive(Debug, Clone)]
pub struct RelayCancelOutput {
    pub task_id: Uuid,
    pub state: RelayTaskState,
}

/// `POST /api/relay/tasks/{id}/handover` (coordinator, F1).
#[derive(Debug, Clone)]
pub struct RelayHandoverInput {
    /// The destination lane: live lease, same crew, not the holder or the
    /// picked reviewer.
    pub to_lane: Uuid,
    /// The handoff note (≤ 600 chars, no secrets); empty defaults to the
    /// move itself.
    pub note: String,
}

/// `POST /api/relay/tasks/{id}/handover` (coordinator, F1).
#[derive(Debug, Clone)]
pub struct RelayHandoverOutput {
    pub task_id: Uuid,
    pub state: RelayTaskState,
    pub round: i32,
}

/// `POST /api/relay/tasks/{id}/steps` (holder, F8).
#[derive(Debug, Clone)]
pub struct RelayStepInput {
    /// Stable within the task; upserts by this.
    pub key: String,
    pub title: String,
    pub state: RelayStepState,
    /// Required on `skipped`, forbidden elsewhere.
    pub reason: Option<String>,
}

/// `POST /api/relay/tasks/{id}/steps` (holder, F8).
#[derive(Debug, Clone)]
pub struct RelayStepOutput {
    pub key: String,
    pub title: String,
    pub state: RelayStepState,
    pub reason: Option<String>,
    pub updated_at: String,
    /// True when the post created the key (the stream reads add/update).
    pub created: bool,
}

/// `POST /api/relay/crews/{id}/close` (coordinator, F3).
#[derive(Debug, Clone)]
pub struct RelayCloseOutput {
    pub crew_id: Uuid,
    pub status: String,
    /// Each dead-lease lane the close released (#398), with the task it
    /// held, now `interrupted`.
    pub released: Vec<(Uuid, Option<Uuid>)>,
}

/// One reported file. No `outside_owned`: the broker computes it from the
/// task's `owned_paths` (CONTRACT §3c), never trusts the lane's claim.
#[derive(Debug, Clone)]
pub struct RelayFileInput {
    pub path: String,
    pub added: i64,
    pub removed: i64,
}

#[derive(Debug, Clone)]
pub struct RelayGateInput {
    pub cmd: String,
    pub exit: i32,
    pub counts: Option<String>,
}

/// `POST /api/relay/tasks/{id}/report`. `changed` is the summary sent with
/// the request for review (`body_md`, ≤ 600 chars); `look_at`/`flags` ride
/// props (they are `RelayActionProps.reported` keys; `changed` is not).
/// `telemetry` is the free-form `reported` props tail (validated keys, D83
/// nulls stay null).
#[derive(Debug, Clone)]
pub struct RelayReportInput {
    pub phase: RelayTaskPhase,
    pub round: i32,
    /// F1: a partial turn records the action only — no transition, no
    /// reviewer pick. The action carries `props.partial = true`.
    pub partial: bool,
    pub changed: String,
    pub look_at: Option<String>,
    pub flags: Option<String>,
    pub report_md: Option<String>,
    pub base: Option<String>,
    pub branch: Option<String>,
    pub commits: Vec<String>,
    pub files: Vec<RelayFileInput>,
    pub gates: Vec<RelayGateInput>,
    pub telemetry: serde_json::Value,
}

/// A full report floats the task on the review queue (queue cutover): nobody
/// is named; a lane claims it.
#[derive(Debug, Clone)]
pub struct RelayReportOutput {
    pub state: RelayTaskState,
    pub round: i32,
}

#[derive(Debug, Clone)]
pub struct RelayFindingInput {
    pub severity: RelayFindingSeverity,
    pub class: String,
    pub text: String,
    pub file: Option<String>,
    pub line: Option<i32>,
}

/// `POST /api/relay/tasks/{id}/review`. Findings name seeded
/// `finding_classes` codes (unknown classes are refused).
#[derive(Debug, Clone)]
pub struct RelayReviewInput {
    pub verdict: ReviewVerdict,
    pub summary: String,
    pub findings: Vec<RelayFindingInput>,
    pub probes: Option<i64>,
    pub telemetry: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct RelayReviewOutput {
    pub state: RelayTaskState,
    pub round: i32,
    /// The sprint run an approved Task 0 just activated (its plan
    /// unpacked), for the handler's `run.activated` event.
    pub run_activated: Option<Uuid>,
}

/// One claim (queue cutover): the lane taking a task or a review in its
/// crew, at the claim's time. One shape for both kinds of claim.
#[derive(Debug, Clone, Copy)]
pub struct RelayClaimInput {
    pub user_id: Uuid,
    pub crew_id: Uuid,
    pub lane_id: Uuid,
    pub task_id: Uuid,
    pub now: DateTime<Utc>,
}

/// A claim given back (queue cutover), with the lane's reason.
#[derive(Debug, Clone)]
pub struct RelayReleaseInput {
    pub user_id: Uuid,
    pub lane_id: Uuid,
    pub task_id: Uuid,
    pub reason: Option<String>,
    pub now: DateTime<Utc>,
}

/// An approved Task 0's plan, unpacked into its run (queue cutover).
#[derive(Debug, Clone, Copy)]
pub struct RelayUnpackInput<'a> {
    pub user_id: Uuid,
    pub run_id: Uuid,
    pub task0_id: Uuid,
    pub spec: &'a PlanSpec,
    pub now: DateTime<Utc>,
}

/// One row of `relay.task_queue` for a lane's crew (`GET /api/relay/queue`):
/// the claimable work, read-only, classed for the claim order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayQueueEntry {
    pub task_id: Uuid,
    pub run_id: Option<Uuid>,
    pub title: String,
    pub phase: RelayTaskPhase,
    pub state: RelayTaskState,
    pub round: i32,
    pub repo_key: String,
    pub owned_paths: Vec<String>,
    pub acceptance: Vec<String>,
    pub author_lane_id: Option<Uuid>,
    pub review_claimed_by: Option<Uuid>,
    /// `review_floating | review_claimed | ready_unblocked | ready_claim_early`.
    pub claim_eligibility: String,
    pub unmet_deps: Vec<Uuid>,
    pub state_changed_at: DateTime<Utc>,
}

/// A gate task as the sweeper hands it to the runner (2.8): whose it is and
/// what to gate.
#[derive(Debug, Clone)]
pub struct RelayGateTask {
    pub user_id: Uuid,
    pub crew_id: Uuid,
    pub spec: GateSpec,
}

/// What a gate's outcome did to the approved task it gated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayGateReport {
    /// The agent task (not the broker task).
    pub task_id: Uuid,
    pub state: RelayTaskState,
    /// The ask to the person when the gate could not run (#418 streams it).
    pub asked: Option<Uuid>,
    pub crew_id: Uuid,
}

/// The gate's `asked` options when it cannot run at all.
pub const GATE_RETRY_OPTION: &str = "retry";

pub const GATE_SKIP_OPTION: &str = "skip_gate";

/// `POST /api/relay/tasks/{id}/claim_review` (queue cutover): what the
/// reviewer needs to start, taken from the latest full report.
#[derive(Debug, Clone)]
pub struct RelayClaimedReview {
    pub task_id: Uuid,
    pub title: String,
    pub phase: RelayTaskPhase,
    pub round: i32,
    pub author_lane_code: String,
    /// The report's `changed` summary.
    pub summary: String,
    pub report_md: Option<String>,
    pub branch: Option<String>,
    pub files: serde_json::Value,
}

/// A task a lane took from the pool (`claim_next` / `claim`): what it needs
/// to start, plus whether its upstream deps are done or the claim is early.
#[derive(Debug, Clone)]
pub struct RelayClaimedTask {
    pub task_id: Uuid,
    pub run_id: Option<Uuid>,
    pub title: String,
    pub phase: RelayTaskPhase,
    pub round: i32,
    pub repo_key: String,
    pub owned_paths: Vec<String>,
    pub acceptance: Vec<String>,
    pub deps_status: DepsStatus,
    /// The deps not done yet, in id order; empty when satisfied.
    pub unmet_deps: Vec<Uuid>,
    /// The checkpoint a previous holder left (kept across interrupt and
    /// re-offer); `{}` for a fresh task.
    pub checkpoint: serde_json::Value,
}

/// What `POST /api/relay/tasks/claim_next` handed the lane: a floating
/// review first, else a ready task (unblocked before claim-early), else
/// nothing — and nothing is not an error.
#[derive(Debug, Clone)]
pub enum RelayClaim {
    Review(RelayClaimedReview),
    Task(RelayClaimedTask),
    None,
}

/// `POST /api/relay/tasks/{id}/release`: what went back, and the task's
/// state after.
#[derive(Debug, Clone)]
pub struct RelayReleaseOutput {
    pub task_id: Uuid,
    pub kind: ReleaseKind,
    pub state: RelayTaskState,
}

/// `POST /api/relay/tasks/{id}/checkpoint` (F07): an in-turn save by the
/// holder — merged into `tasks.checkpoint`, steps posted through the F8
/// path, nothing moves.
#[derive(Debug, Clone)]
pub struct RelayCheckpointInput {
    pub current_step: Option<String>,
    pub notes: Option<String>,
    pub steps: Vec<RelayStepInput>,
}

/// What a checkpoint stored: when, and each step as it now stands (the
/// stream carries them as step events, #418).
#[derive(Debug, Clone)]
pub struct RelayCheckpointOutput {
    pub checkpointed_at: DateTime<Utc>,
    pub steps: Vec<RelayStepOutput>,
}

/// `POST /relay/runs` (person): a sprint run over backlog items, drafted
/// with no crew (#419); `start` starts it in the same step. The crew (at
/// start) is the named one, else the user's single active crew. `config`
/// carries the gate inputs (`base_checkout`, `base_branch`, `verify_cmd`,
/// `auto_merge`) as the handler validated them.
#[derive(Debug, Clone)]
pub struct RelayCreateRunInput {
    pub crew_id: Option<Uuid>,
    /// Start it now (one step when a crew is ready); else a draft.
    pub start: bool,
    pub title: String,
    pub goal: String,
    pub item_ids: Vec<Uuid>,
    /// Else the crew's, else the first item's.
    pub repo_key: Option<String>,
    /// Else the crew's.
    pub workspace_id: Option<Uuid>,
    pub config: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct RelayCreateRunOutput {
    pub run_id: Uuid,
    /// Set once started: the crew and Task 0 (the planning task, ready in
    /// the pool). A draft has neither.
    pub started: Option<RelayStartedRun>,
}

/// A live-lane check (#398, #161: typed inputs, not five positional ones):
/// whose crew, the clock to judge leases at (None = the transaction's), and
/// the one lane to leave out (the closing caller).
struct LiveLaneQuery {
    user_id: Uuid,
    crew_id: Uuid,
    at: Option<DateTime<Utc>>,
    except: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct RelayStartedRun {
    pub run_id: Uuid,
    pub crew_id: Uuid,
    pub planning_task_id: Uuid,
}

const RUN_LIST_SELECT: &str = "select id, crew_id, title, goal, state::text as state, repo_key,
        workspace_id, created_at, started_at, completed_at, delete_after, total_tasks,
        done_tasks, members
   from relay.run_list where user_id = $1";

/// A run's cancel (#419): what it stopped and what it gave back.
#[derive(Debug, Clone)]
pub struct RelayCancelledRun {
    pub run_id: Uuid,
    /// Null for a draft.
    pub crew_id: Option<Uuid>,
    pub cancelled_tasks: Vec<Uuid>,
    /// Items back on the backlog.
    pub returned_items: Vec<Uuid>,
}

/// The acceptance lines Task 0 is minted with: what the peer reviewer
/// checks the plan against.
pub const RELAY_TASK0_ACCEPTANCE: [&str; 3] = [
    "report_md carries a ```json plan block: tasks[{key,title,phase,owned_paths,acceptance,deps}]",
    "no cycles; every dep names a key; owned_paths disjoint across parallel tasks",
    "every task sized to 1–3 turns",
];

/// Who a decision waits on: the person, or one lane (Q1: a uuid, never a code).
#[derive(Debug, Clone)]
pub enum RelayAskedOf {
    Person,
    Lane(Uuid),
}

#[derive(Debug, Clone)]
pub struct RelayDecisionOption {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
}

/// `POST /api/relay/decisions`. Asking blocks every task in `blocks`
/// (working/in_review/assigned → blocked, remembering where); answering
/// resumes them.
#[derive(Debug, Clone)]
pub struct RelayAskInput {
    /// The ask's own task (crew-level asks carry none).
    pub task_id: Option<Uuid>,
    pub question: String,
    pub context: Option<String>,
    /// Buttons: empty when the decision is a form (#389 D2).
    pub options: Vec<RelayDecisionOption>,
    pub recommended: Option<String>,
    /// A form: `{schema, layout?}`, the closed subset `relay::decision_schema`
    /// checks (#389 D1). `None` for an options decision.
    pub response: Option<serde_json::Value>,
    pub blocks: Vec<Uuid>,
    pub asked_of: RelayAskedOf,
}

#[derive(Debug, Clone)]
pub struct RelayAskOutput {
    pub decision_id: Uuid,
}

/// Answering a decision: the action id plus the task it unblocks, if
/// the decision hangs off one (F8 streams the task id).
#[derive(Debug, Clone)]
pub struct RelayAnswerOutput {
    pub action_id: Uuid,
    pub task_id: Option<Uuid>,
    /// The decision's crew (the stream names it, #418).
    pub crew_id: Uuid,
}

/// `POST /api/relay/decisions/{id}/answer` (person and lane share it; the
/// daemon stamps the caller). Only the asked-of party answers.
#[derive(Debug, Clone)]
pub struct RelayAnswerInput {
    /// The pick, for an options decision.
    pub option: Option<String>,
    /// The values, keyed by property name, for a form decision (#389 D3).
    pub values: Option<serde_json::Value>,
    pub note: Option<String>,
}

/// Who performs a surfaced op. Person callers name their surface
/// (desktop/dojo); lane callers are stamped `lane` by the daemon (Q12).
#[derive(Debug, Clone)]
pub enum RelayCaller {
    Person { surface: RelaySurface },
    Lane { lane_id: Uuid },
}

/// `message.props.to` (Q2, settled).
#[derive(Debug, Clone)]
pub enum RelayMessageTo {
    Coordinator,
    Lane { lane_id: Uuid },
    Everyone,
    Person,
}

/// Person (`POST /relay/messages`) and lane (`POST /api/relay/messages`)
/// share the store op; the caller decides the stamp.
#[derive(Debug, Clone)]
pub struct RelayMessageInput {
    pub to: RelayMessageTo,
    pub task_id: Option<Uuid>,
    pub text: String,
    /// A nudge (lanes.md §15): why, and how long the wait has run.
    pub nudge: Option<RelayNudge>,
}

/// The person's nudge on a message (#419; CONTRACT §3f-bis).
#[derive(Debug, Clone)]
pub struct RelayNudge {
    /// One of `relay::NUDGE_REASONS`; the props check holds it.
    pub reason: String,
    pub waiting_min: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RelayMessageOutput {
    pub message_id: Uuid,
}

/// `POST /api/relay/tasks/{id}/merge` (coordinator). Empty `commits` means
/// done with nothing to merge (a mockup, an analysis).
#[derive(Debug, Clone)]
pub struct RelayMergeInput {
    pub commits: Vec<String>,
    pub into: String,
    pub gates: Vec<RelayGateInput>,
    pub note: String,
}

/// What one sweeper pass did.
#[derive(Debug, Clone)]
pub struct RelaySweepReport {
    pub expired_leases: u64,
    pub interrupted_tasks: u64,
    pub reoffered_tasks: u64,
    /// Resource grants past their TTL, expired this pass (item 3).
    pub expired_resource_leases: u64,
    /// Queued requests auto-granted this pass (item 3).
    pub granted_from_queue: u64,
    /// Lanes whose lease expired this pass, as `(crew_id, lane_id)`.
    pub expired_lanes: Vec<(Uuid, Uuid)>,
    /// Lanes whose limit pause ended this pass (at `limit_resumes_at`), as
    /// `(crew_id, lane_id)` (F03: the sweeper ends a pause, never a beat).
    pub resumed_lanes: Vec<(Uuid, Uuid)>,
    /// Review claims released this pass: the reviewer's lease lapsed past
    /// `REVIEW_CLAIM_GRACE_SECS` or the reviewer unregistered.
    pub released_reviews: u64,
    /// `tasks/wait` holds dropped this pass: the lane unregistered or its
    /// lease lapsed (F06).
    pub evicted_waiters: u64,
    /// Floating reviews nudged to everyone this pass (one per task per
    /// `NUDGE_AFTER_SECS` window).
    pub nudged: u64,
    /// Every task this pass changed, and how, in pass order.
    pub task_changes: Vec<(Uuid, RelaySweptTask)>,
    /// Sprint runs this pass completed (every task done or cancelled), as
    /// `(run_id, crew_id)`.
    pub completed_runs: Vec<(Uuid, Uuid)>,
    /// Ended runs this pass archived, as `(run_id, crew_id)` (#393).
    pub archived_runs: Vec<(Uuid, Uuid)>,
    /// Archived runs this pass purged past 30 days (#393).
    pub deleted_runs: Vec<Uuid>,
    /// Closed crews this pass archived (#393). No event shape: the crew
    /// already left Now on close.
    pub archived_crews: u64,
    /// Ready broker tasks whose deps are all done, oldest first, at most
    /// one per pass — the gate (2.8) runs them after the commit; the pass
    /// itself moves nothing (a lost daemon leaves no stuck task).
    pub gate_tasks: Vec<Uuid>,
}

/// What a sweeper pass did to one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelaySweptTask {
    /// Its lane's lease expired or its lane is limit-paused.
    Interrupted,
    /// The grace passed: back in the pool for another lane.
    Reoffered,
    /// Its review claim lapsed: floating again for another reviewer.
    ReviewReleased,
}

/// `POST /api/relay/resources/request` (item 3): the lease input carries an
/// optional floor override so tests pin the grant/refuse paths on any disk;
/// the handlers always pass `None` (the ruled constants).
#[derive(Debug, Clone)]
pub struct RelayResourceRequest {
    pub resource: String,
    pub floors: Option<RelayFloors>,
}

/// A resource request's answer (item 3, Q9): the grant shape, with
/// `position` present only while queued and the stamp pair present only
/// while granted.
#[derive(Debug, Clone)]
pub struct RelayResourceGrant {
    pub lease_id: Uuid,
    pub state: RelayLeaseState,
    pub resource: String,
    pub disk_free_gb: Option<u64>,
    pub swap_free_gb: Option<u64>,
    pub disk_floor_gb: u64,
    pub swap_floor_gb: u64,
    pub granted_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub position: Option<u64>,
}

/// A resource release's answer (item 3): the released row plus the next
/// queued request the release auto-granted, if any.
#[derive(Debug, Clone)]
pub struct RelayResourceRelease {
    pub lease_id: Uuid,
    pub resource: String,
    pub granted_next: Option<Uuid>,
}

/// A manual triage item, as the person adds it.
#[derive(Debug, Clone)]
pub struct RelayTriageInput {
    pub title: String,
    pub kind: RelayItemKind,
    pub repo_key: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub tags: Vec<String>,
}

/// `RelayFilter`: empty narrows nothing (the main window).
#[derive(Debug, Clone)]
pub struct RelayReadFilter {
    pub workspace_id: Option<Uuid>,
    pub repo_key: Option<String>,
}

// ─── Small helpers ───

/// A database failure under a valid request is a 500, never a fabricated row.
fn db_err(e: sqlx_core::Error) -> RelayError {
    RelayError::Internal(format!("relay store: {e}"))
}

/// True when the error is a unique-violation (23505): the second
/// coordinator, a busy lane, an already-answered decision.
fn is_unique_violation(e: &sqlx_core::Error) -> bool {
    matches!(e, sqlx_core::Error::Database(d) if d.is_unique_violation())
}

/// Mint a v7 id (the DDL's `*_id_v7` checks require position 15 = `7`).
fn new_id() -> Uuid {
    Uuid::now_v7()
}

// ─── Resource-lease props (item 3, decision 8) ───

/// The ruled floors, when no override applies.
fn ruled_floors() -> RelayFloors {
    RelayFloors { disk_gb: DISK_FLOOR_GB, swap_gb: SWAP_FLOOR_GB }
}

/// The floor override a row persists, if it carries a well-formed one
/// (`props.floors`, present only when the request carried an override).
fn floors_from_props(props: &serde_json::Value) -> Option<RelayFloors> {
    let disk = props.get("floors")?.get("disk_gb")?.as_u64()?;
    let swap = props.get("floors")?.get("swap_gb")?.as_u64()?;
    Some(RelayFloors { disk_gb: disk, swap_gb: swap })
}

fn some_or_null(n: Option<u64>) -> serde_json::Value {
    n.map(serde_json::Value::from).unwrap_or(serde_json::Value::Null)
}

/// A judged row's props: the persisted override plus the grant-time
/// numbers and, on refusal, the reason.
fn judged_resource_props(
    floors: Option<RelayFloors>,
    disk_free_gb: Option<u64>,
    swap_free_gb: Option<u64>,
    reason: Option<&str>,
) -> serde_json::Value {
    let mut props = serde_json::Map::new();
    if let Some(f) = floors {
        props.insert("floors".into(), json!({"disk_gb": f.disk_gb, "swap_gb": f.swap_gb}));
    }
    props.insert("disk_free_gb".into(), some_or_null(disk_free_gb));
    props.insert("swap_free_gb".into(), some_or_null(swap_free_gb));
    if let Some(reason) = reason {
        props.insert("reason".into(), serde_json::Value::from(reason));
    }
    serde_json::Value::Object(props)
}

/// A relay enum as its DB/JSON word, reusing the serde spelling
/// (`in_review`, `changes_requested`, …).
fn word<T: serde::Serialize>(v: T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn parse_state(s: &str) -> Result<RelayTaskState, RelayError> {
    serde_json::from_str::<RelayTaskState>(&format!("\"{s}\""))
        .map_err(|_| RelayError::Validation(format!("unknown task state: {s}")))
}

fn parse_phase(s: &str) -> Result<RelayTaskPhase, RelayError> {
    serde_json::from_str::<RelayTaskPhase>(&format!("\"{s}\""))
        .map_err(|_| RelayError::Validation(format!("unknown task phase: {s}")))
}

fn parse_role(s: &str) -> Result<RelayRole, RelayError> {
    serde_json::from_str::<RelayRole>(&format!("\"{s}\""))
        .map_err(|_| RelayError::Validation(format!("unknown lane role: {s}")))
}

fn parse_provider(s: &str) -> Result<RelayTicketProvider, RelayError> {
    serde_json::from_str::<RelayTicketProvider>(&format!("\"{s}\""))
        .map_err(|_| RelayError::Validation(format!("unknown ticket provider: {s}")))
}

fn parse_item_kind(s: &str) -> Result<RelayItemKind, RelayError> {
    serde_json::from_str::<RelayItemKind>(&format!("\"{s}\""))
        .map_err(|_| RelayError::Validation(format!("unknown item kind: {s}")))
}

/// A person-facing summary: ≤ 600 chars, no secrets.
fn check_summary(text: &str, what: &str) -> Result<(), RelayError> {
    check_summary_len(text)
        .map_err(|n| RelayError::Validation(format!("{what} too long: {n} > 600 chars")))?;
    guard_markdown(text).map_err(|kinds| {
        RelayError::Validation(format!("{what} looks like a secret ({})", kinds.join(", ")))
    })?;
    Ok(())
}

/// A stamp as the screen reads it: RFC 3339 with `Z`.
fn iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

/// Grant a freed slot to its first waiter (item 3, Q1): FIFO by
/// broker-minted id, floors re-checked per waiter against fresh
/// machine numbers — a waiter that now fails is refused instead and
/// the broker tries the next. Returns the granted row's id, if any.
async fn grant_next_waiter(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    resource: &str,
    now: DateTime<Utc>,
) -> Result<Option<Uuid>, RelayError> {
    loop {
        let waiter: Option<(Uuid, Uuid, serde_json::Value)> = sqlx_core::query_as::query_as(
            "select id, lane_id, props from relay.leases
             where kind = 'resource' and resource = $1 and state = 'queued'
             order by id limit 1",
        )
        .bind(resource)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let Some((id, lane_id, props)) = waiter else {
            return Ok(None);
        };
        // F10: a waiter whose lane lease lapsed cannot take the slot — its
        // row is refused (lane_dead) and the next waiter is tried.
        let live: bool = sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.leases
               where lane_id = $1 and kind = 'lane' and state = 'granted'
                 and expires_at > $2)",
        )
        .bind(lane_id)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_err)?;
        if !live {
            sqlx_core::query::query(
                "update relay.leases set state = 'refused'::relay.lease_state, props = $1
                 where id = $2",
            )
            .bind(judged_resource_props(floors_from_props(&props), None, None, Some("lane_dead")))
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
            continue;
        }
        let floors = floors_from_props(&props).unwrap_or_else(ruled_floors);
        let disk = disk_free_gb();
        let swap = swap_free_gb();
        match decide_resource_grant(disk, swap, &floors) {
            ResourceGrant::Granted => {
                sqlx_core::query::query(
                    "update relay.leases set state = 'granted'::relay.lease_state,
                            granted_at = $1, expires_at = $2, props = $3
                     where id = $4",
                )
                .bind(now)
                .bind(now + Duration::seconds(RESOURCE_LEASE_TTL_SECS as i64))
                .bind(judged_resource_props(floors_from_props(&props), disk, swap, None))
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
                return Ok(Some(id));
            }
            ResourceGrant::Refused { reason } => {
                sqlx_core::query::query(
                    "update relay.leases set state = 'refused'::relay.lease_state, props = $1
                     where id = $2",
                )
                .bind(judged_resource_props(floors_from_props(&props), disk, swap, Some(&reason)))
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
            }
        }
    }
}

/// Free disk on the volume holding the user's home, in GiB (`df -g` units) —
/// `/` on a single-volume Unix, the system drive on Windows. Null when
/// unreadable — the screen degrades, the read never fails for it.
fn disk_free_gb() -> Option<u64> {
    let home = sensei_foundation::config::try_home_dir()?;
    let disks: Vec<(std::path::PathBuf, u64)> = sysinfo::Disks::new_with_refreshed_list()
        .iter()
        .map(|d| (d.mount_point().to_path_buf(), d.available_space()))
        .collect();
    free_on(&home, &disks)
}

/// Free GiB on the deepest mount point that holds `path`, from
/// `(mount point, available bytes)` pairs.
fn free_on(path: &std::path::Path, disks: &[(std::path::PathBuf, u64)]) -> Option<u64> {
    disks
        .iter()
        .filter(|(mount, _)| path.starts_with(mount))
        .max_by_key(|(mount, _)| mount.components().count())
        .map(|(_, free)| free / 1024 / 1024 / 1024)
}

/// Free swap, in GiB. macOS reads `vm.swapusage`; anywhere else (or on any
/// failure) it is null — degraded, never fatal.
#[cfg(target_os = "macos")]
fn swap_free_gb() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::xsw_usage>::uninit();
    let mut len = std::mem::size_of::<libc::xsw_usage>() as libc::size_t;
    let r = unsafe {
        libc::sysctlbyname(
            c"vm.swapusage".as_ptr(),
            usage.as_mut_ptr() as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return None;
    }
    let usage = unsafe { usage.assume_init() };
    Some(usage.xsu_avail / 1024 / 1024 / 1024)
}

#[cfg(not(target_os = "macos"))]
fn swap_free_gb() -> Option<u64> {
    None
}

/// The reported-props keys that count as telemetry: a turn "reports" when
/// any of these is present and non-null (derived; the screen's
/// `reported_turns of turns` is telemetry coverage, not work product —
/// files/gates/commits don't count).
/// The deps of a task that are not done yet, in id order — the one rule
/// behind the report gate, the queue's classing and the task header
/// (`relay.task_queue` computes the same in SQL). Cancelled is not done.
async fn unmet_deps<'e, E>(
    executor: E,
    user_id: Uuid,
    deps: &[Uuid],
) -> Result<Vec<Uuid>, RelayError>
where
    E: sqlx_core::executor::Executor<'e, Database = sqlx_postgres::Postgres>,
{
    if deps.is_empty() {
        return Ok(Vec::new());
    }
    sqlx_core::query_scalar::query_scalar(
        "select id from relay.tasks_all
         where user_id = $1 and id = any ($2) and state <> 'done'
         order by id",
    )
    .bind(user_id)
    .bind(deps)
    .fetch_all(executor)
    .await
    .map_err(db_err)
}

/// The `set` clause that ends a limit pause: one shape for the sweeper (at
/// `limit_resumes_at`), `limit_resume` (early) and `reregister` (no stale
/// pause survives the round trip).
const LIMIT_PAUSE_CLEAR: &str =
    "limit_paused_at = null, limit_scope = null, limit_resumes_at = null, limit_note = null";

/// Lane codes sort numerically (`L2` before `L10`), then lexicographically.
fn code_rank(code: &str) -> (i64, &str) {
    let n = code.strip_prefix('L').and_then(|n| n.parse::<i64>().ok()).unwrap_or(i64::MAX);
    (n, code)
}

// ─── The store ───

/// A decision's option buttons, shaped (`detail` null when absent). A form
/// decision carries no `options` key and reads an empty list (#389 D2).
fn decision_options_json(props: &serde_json::Value) -> Vec<serde_json::Value> {
    props
        .get("options")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .map(|o| {
            serde_json::json!({
                "id": o.get("id"),
                "label": o.get("label"),
                "detail": o.get("detail").cloned().unwrap_or(serde_json::Value::Null),
            })
        })
        .collect()
}

/// The columns one queue row is shaped from (`relay.items`).
type QueueItemCols = (
    Uuid,
    Option<String>,
    Option<Uuid>,
    String,
    String,
    Option<Vec<String>>,
    Option<Uuid>,
    Option<String>,
    Option<String>,
    Option<i32>,
);

/// Where a queue row stands: the two halves of `/relay/queue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueStage {
    Triage,
    Backlog,
}

impl QueueStage {
    pub fn word(self) -> &'static str {
        match self {
            QueueStage::Triage => "triage",
            QueueStage::Backlog => "backlog",
        }
    }
}

/// One queue row as `/relay/queue` shows it, and the id the screen keys it
/// by. A triage row has exactly one identity — a manual item by its id, a
/// ticketed one by its ticket (`provider:key`, slice 2's tracker rows have
/// no item at all); a backlog row is always an item.
fn queue_item_json(
    stage: QueueStage,
    (id, repo_key, workspace_id, kind, title, tags, added_by, provider, key, position): QueueItemCols,
) -> Result<(String, serde_json::Value), RelayError> {
    let ticket = match (&provider, &key) {
        (Some(provider), Some(key)) => Some(serde_json::json!({
            "provider": word(parse_provider(provider)?),
            "key": key,
            "url": serde_json::Value::Null,
        })),
        _ => None,
    };
    let kind = word(parse_item_kind(&kind)?);
    let workspace_id = workspace_id.map(|id| id.to_string());
    let tags = tags.unwrap_or_default();
    Ok(match stage {
        QueueStage::Triage => {
            let (item_id, screen_id) = match &ticket {
                Some(t) => (
                    serde_json::Value::Null,
                    format!(
                        "{}:{}",
                        t["provider"].as_str().unwrap_or_default(),
                        key.unwrap_or_default()
                    ),
                ),
                None => (serde_json::json!(id.to_string()), id.to_string()),
            };
            (
                screen_id,
                serde_json::json!({
                    "repo_key": repo_key,
                    "workspace_id": workspace_id,
                    "kind": kind,
                    "title": title,
                    "tags": tags,
                    "sprint": serde_json::Value::Null,
                    "added_by_you": added_by.is_none(),
                    "item_id": item_id,
                    "ticket": ticket.unwrap_or(serde_json::Value::Null),
                }),
            )
        }
        QueueStage::Backlog => (
            id.to_string(),
            serde_json::json!({
                "item_id": id.to_string(),
                "repo_key": repo_key,
                "workspace_id": workspace_id,
                "kind": kind,
                "title": title,
                "tags": tags,
                "sprint": serde_json::Value::Null,
                "ticket": ticket.unwrap_or(serde_json::Value::Null),
                "added_by_you": added_by.is_none(),
                "position": position.unwrap_or(i32::MAX),
            }),
        ),
    })
}

impl PgStore {
    /// The catalogue's names for a relay read: one query; a failure fails the
    /// read, never an unnamed lane (#455).
    async fn relay_catalogue_names(
        &self,
    ) -> Result<sensei_model::model::catalogue::CatalogueNames, RelayError> {
        self.catalogue_names().await.map_err(RelayError::Internal)
    }

    /// A lane leaves, inside the caller's transaction: its lease released,
    /// its held task suspended (`interrupted`, named in the answer), its
    /// resource grants freed to their next waiters. The lane's own
    /// unregister, the person's crew close (#419) and the lane close's
    /// release of dead-lease lanes (#398) share it.
    async fn relay_unregister_tx(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        crew_id: Uuid,
        lane_id: Uuid,
    ) -> Result<Option<Uuid>, RelayError> {
        sqlx_core::query::query(
            "update relay.lanes set unregistered_at = current_timestamp where id = $1",
        )
        .bind(lane_id)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        sqlx_core::query::query(
            "update relay.leases set state = 'released'::relay.lease_state,
                    released_at = current_timestamp
             where id = (
               select id from relay.leases
               where lane_id = $1 and kind = 'lane' and state = 'granted'
               order by granted_at desc nulls last, id desc limit 1)",
        )
        .bind(lane_id)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        // A voluntary leave suspends the lane's work like a lost lease; the
        // lane id stays on the task (resume keeps its place; reoffer clears).
        // Block memory clears with it: only a blocked task remembers where
        // it was (the tasks_blocked_memory check; cancel's precedent). A
        // report in review floats on the queue: not the lane's to lose.
        // `for update`: a task a racing writer (a person's cancel_run)
        // moved on meanwhile drops out of the read, so the leave never
        // writes over it.
        let task: Option<(Uuid, String, i32, String)> = sqlx_core::query_as::query_as(
            "select id, state::text, round, phase::text from relay.tasks
             where user_id = $1 and lane_id = $2
               and state in ('assigned', 'working', 'rework', 'blocked')
             for update",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let interrupted = task.as_ref().map(|(task_id, ..)| *task_id);
        if let Some((task_id, state, round, phase)) = task {
            let next = transition(parse_state(&state)?, TaskEvent::LeaseLost)
                .map_err(|_| RelayError::Conflict("task cannot be suspended".into()))?;
            sqlx_core::query::query(
                "update relay.tasks set state = $1::relay.task_state,
                        blocked_from_state = null,
                        state_changed_at = current_timestamp
                 where user_id = $2 and id = $3",
            )
            .bind(word(next))
            .bind(user_id)
            .bind(task_id)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
            sqlx_core::query::query(
                "insert into relay.actions
                   (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props)
                 values ($1, $2, $3, $4, $5, 'interrupted'::relay.action_kind, $6,
                         $7::relay.task_phase, '{}')",
            )
            .bind(user_id)
            .bind(new_id())
            .bind(crew_id)
            .bind(task_id)
            .bind(lane_id)
            .bind(round)
            .bind(phase)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
        }
        // Item 3 (Q7): the lane's held resource grants release with it
        // (DB clock, like the lane stamps above), and each freed slot
        // auto-grants its next waiter. `current_timestamp` is the
        // transaction's clock, so the grant stamps match the release.
        let freed: Vec<String> = sqlx_core::query_scalar::query_scalar(
            "update relay.leases set state = 'released'::relay.lease_state,
                    released_at = current_timestamp
             where lane_id = $1 and kind = 'resource' and state = 'granted'
             returning resource",
        )
        .bind(lane_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        if !freed.is_empty() {
            let now: DateTime<Utc> =
                sqlx_core::query_scalar::query_scalar("select current_timestamp")
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(db_err)?;
            for resource in &freed {
                grant_next_waiter(tx, resource, now).await?;
            }
        }
        Ok(interrupted)
    }

    /// Plan an item into an unassigned task (coordinator only). From an item,
    /// title/repo/workspace default from it and it moves to `planned`; manual
    /// plans name their own. A task without a repository is refused.
    /// The caller's crew, or why a coordinator-only op refuses: an unknown
    /// lane is `NotFound`, a contributor is `Forbidden`. (Lane roles never
    /// change after register, so this read sits outside the op's txn.)
    async fn relay_crew_of_coordinator(
        &self,
        user_id: Uuid,
        caller_lane: Uuid,
    ) -> Result<Uuid, RelayError> {
        // Live or archived (#393): an archived coordinator still names its
        // crew, so closed-crew writes answer 409 instead of 404.
        let row: Option<(Uuid, String)> = sqlx_core::query_as::query_as(
            "select crew_id, role::text from relay.lanes_all where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(caller_lane)
        .fetch_optional(self.pool())
        .await
        .map_err(db_err)?;
        let Some((crew_id, role)) = row else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if parse_role(&role)? != RelayRole::Coordinator {
            return Err(RelayError::Forbidden("coordinator only".into()));
        }
        Ok(crew_id)
    }

    async fn relay_require_crew_open(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        crew_id: Uuid,
    ) -> Result<(), RelayError> {
        let status: Option<String> = sqlx_core::query_scalar::query_scalar(
            "select status from relay.crews where user_id = $1 and id = $2 for share",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        if status.as_deref() == Some("closed") {
            return Err(RelayError::Conflict("crew is closed".into()));
        }
        if status.is_none() {
            // No live row: an archived crew is closed, not missing (#393).
            let archived: bool = sqlx_core::query_scalar::query_scalar(
                "select exists (select 1 from relay_archive.crews where user_id = $1 and id = $2)",
            )
            .bind(user_id)
            .bind(crew_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(db_err)?;
            if archived {
                return Err(RelayError::Conflict("crew is closed".into()));
            }
        }
        Ok(())
    }

    /// Lock order for a task write (#398): the crew row first. A close
    /// holds the crew `for update`, then its dead lanes, then their held
    /// tasks; a write that locked a task first and then waited on the crew
    /// for its `relay.actions` foreign keys would deadlock it (40P01). The
    /// crew is held `for key share` — the lock those keys take anyway —
    /// so only a close waits on it, never a heartbeat or another writer.
    async fn relay_hold_crew(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        crew_id: Uuid,
    ) -> Result<(), RelayError> {
        let held: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select id from relay.crews where user_id = $1 and id = $2 for key share",
        )
        .bind(user_id)
        .bind(crew_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        held.map(|_| ()).ok_or_else(|| RelayError::NotFound("crew not found".into()))
    }

    /// A lane's task write takes its crew row first (`relay_hold_crew`),
    /// then reads the lane afresh: a close that released the lane while
    /// the write waited answers `410`, so a released lane never writes
    /// over the task the close interrupted. Returns the lane's crew.
    async fn relay_hold_lane_crew(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
        lane_id: Uuid,
    ) -> Result<Uuid, RelayError> {
        let crew_id: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
            "select crew_id from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_err)?;
        let Some(crew_id) = crew_id else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        Self::relay_hold_crew(tx, user_id, crew_id).await?;
        let unregistered: Option<DateTime<Utc>> = sqlx_core::query_scalar::query_scalar(
            "select unregistered_at from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(lane_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_err)?;
        if unregistered.is_some() {
            return Err(RelayError::Gone("lane unregistered; reregister to resume".into()));
        }
        Ok(crew_id)
    }

    /// The user's single active crew (queue cutover): a register without
    /// `crew_id` and a run without one both land here. None or several are
    /// the caller's to resolve (`relay_no_active_crew`,
    /// `relay_crew_ambiguous`), never a guess. Returns the crew's id,
    /// repo_key and workspace_id. The open crews are held `for share`, as
    /// the open-crew gate holds one: a crew a racing close holds is read
    /// after the close commits and drops out, so a closed crew is never
    /// joined. Every open crew is read (no `limit`): a row that drops out
    /// after the wait must not hide a third crew from the count.
    async fn relay_single_active_crew(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        user_id: Uuid,
    ) -> Result<(Uuid, Option<String>, Option<Uuid>), RelayError> {
        let active: Vec<(Uuid, Option<String>, Option<Uuid>)> = sqlx_core::query_as::query_as(
            "select id, repo_key, workspace_id from relay.crews
             where user_id = $1 and status <> 'closed'
             order by started_at, id for share",
        )
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        match active.as_slice() {
            [] => Err(RelayError::NoActiveCrew),
            [one] => Ok(one.clone()),
            _ => Err(RelayError::CrewAmbiguous),
        }
    }

    /// The claim guard shared by `claim_next`, `claim` and `claim_review`:
    /// the lane exists (404), is registered (410), is not limit-paused (409)
    /// and holds a live lease (409 — the assign's precedent, F5). Returns
    /// the lane's crew; the caller checks the crew is open inside its
    /// transaction.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    async fn relay_require_claimable_lane(
        &self,
        user_id: Uuid,
        lane_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Uuid, RelayError> {
        let lane: Option<(Uuid, Option<DateTime<Utc>>, Option<DateTime<Utc>>)> =
            sqlx_core::query_as::query_as(
                "select crew_id, unregistered_at, limit_paused_at from relay.lanes
                 where user_id = $1 and id = $2",
            )
            .bind(user_id)
            .bind(lane_id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_err)?;
        let Some((crew_id, unregistered_at, limit_paused_at)) = lane else {
            return Err(RelayError::NotFound("lane not found".into()));
        };
        if unregistered_at.is_some() {
            return Err(RelayError::Gone("lane unregistered".into()));
        }
        if limit_paused_at.is_some() {
            return Err(RelayError::Conflict("lane is limit-paused".into()));
        }
        let live: bool = sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.leases
               where lane_id = $1 and kind = 'lane' and state = 'granted'
                 and expires_at > $2)",
        )
        .bind(lane_id)
        .bind(now)
        .fetch_one(self.pool())
        .await
        .map_err(db_err)?;
        if !live {
            return Err(RelayError::Conflict("lane has no live lease".into()));
        }
        Ok(crew_id)
    }

    /// The review-claim write, inside the caller's transaction: the task is
    /// locked; it must sit `in_review` in `crew_id`, authored by another
    /// lane. A floating review is claimed (the claim plus a `review_claimed`
    /// action replying to the latest report), the lane's own claim is a
    /// no-op, another lane's is a conflict. Returns what the reviewer
    /// starts from.
    // Wide rows are inherent to the reads: one round trip per shape,
    // destructured at the use site.
    #[allow(clippy::type_complexity)]
    async fn relay_claim_review_in_tx(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        input: RelayClaimInput,
    ) -> Result<RelayClaimedReview, RelayError> {
        let RelayClaimInput { user_id, crew_id, lane_id: caller_lane, task_id, now } = input;
        // Locked for the claim: two lanes racing on one review serialise
        // here, and the loser reads the winner's claim.
        let task: Option<(Uuid, Option<Uuid>, String, String, i32, String, Option<Uuid>)> =
            sqlx_core::query_as::query_as(
                "select crew_id, lane_id, state::text, phase::text, round, title, review_claimed_by
                 from relay.tasks where user_id = $1 and id = $2 for update",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        let Some((task_crew, author, state, phase, round, title, claimed_by)) = task else {
            return Err(RelayError::NotFound("task not found".into()));
        };
        if task_crew != crew_id {
            return Err(RelayError::NotFound("task not found".into()));
        }
        let cur = parse_state(&state)?;
        if cur != RelayTaskState::InReview {
            return Err(RelayError::Conflict(format!(
                "cannot claim the review of a {} task",
                word(cur)
            )));
        }
        let Some(author) = author else {
            return Err(RelayError::Internal("a task in review has no author lane".into()));
        };
        if author == caller_lane {
            return Err(RelayError::Validation("a lane never reviews its own task".into()));
        }
        match claimed_by {
            Some(holder) if holder == caller_lane => {}
            Some(_) => return Err(RelayError::Conflict("review is already claimed".into())),
            None => {
                let claimed = sqlx_core::query::query(
                    "update relay.tasks set review_claimed_by = $1, review_claimed_at = $2
                     where user_id = $3 and id = $4",
                )
                .bind(caller_lane)
                .bind(now)
                .bind(user_id)
                .bind(task_id)
                .execute(&mut **tx)
                .await;
                if let Err(e) = claimed {
                    if is_unique_violation(&e) {
                        return Err(RelayError::Conflict("lane already holds a review".into()));
                    }
                    return Err(db_err(e));
                }
                let reply_to: Option<Uuid> = sqlx_core::query_scalar::query_scalar(
                    "select id from relay.actions
                     where user_id = $1 and task_id = $2 and kind = 'reported'
                     order by created_at desc, id desc limit 1",
                )
                .bind(user_id)
                .bind(task_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_err)?;
                let props = json!({});
                validate_props(RelayActionKind::ReviewClaimed, &props)
                    .map_err(|e| RelayError::Internal(format!("claim props: {}", e.message)))?;
                sqlx_core::query::query(
                    "insert into relay.actions
                       (user_id, id, crew_id, task_id, lane_id, kind, round, phase, props,
                        reply_to, created_at)
                     values ($1, $2, $3, $4, $5, 'review_claimed'::relay.action_kind, $6,
                             $7::relay.task_phase, $8, $9, $10)",
                )
                .bind(user_id)
                .bind(new_id())
                .bind(task_crew)
                .bind(task_id)
                .bind(caller_lane)
                .bind(round)
                .bind(phase.as_str())
                .bind(props)
                .bind(reply_to)
                .bind(now)
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
            }
        }
        // What the reviewer starts from: the latest full report.
        let report: Option<(Option<String>, Option<String>, serde_json::Value)> =
            sqlx_core::query_as::query_as(
                "select body_md, report_md, props from relay.actions
                 where user_id = $1 and task_id = $2 and kind = 'reported'
                   and (props->>'partial') is distinct from 'true'
                 order by created_at desc, id desc limit 1",
            )
            .bind(user_id)
            .bind(task_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        let Some((summary, report_md, props)) = report else {
            return Err(RelayError::Internal("a task in review has no report".into()));
        };
        let author_lane_code: String = sqlx_core::query_scalar::query_scalar(
            "select code from relay.lanes where user_id = $1 and id = $2",
        )
        .bind(user_id)
        .bind(author)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(RelayClaimedReview {
            task_id,
            title,
            phase: parse_phase(&phase)?,
            round,
            author_lane_code,
            summary: summary.unwrap_or_default(),
            report_md,
            branch: props.get("branch").and_then(|v| v.as_str()).map(str::to_owned),
            files: props.get("files").cloned().unwrap_or(serde_json::Value::Array(vec![])),
        })
    }

    /// Does the crew have a live lane — registered, holding a granted lane
    /// lease not past its end at `at` (the transaction's clock when `None`)?
    /// `except` leaves one lane out (the closing caller). Run start and the
    /// lane close (#398) share it: liveness is the lease, not the flag.
    async fn relay_crew_has_live_lane(
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        query: LiveLaneQuery,
    ) -> Result<bool, RelayError> {
        let LiveLaneQuery { user_id, crew_id, at, except } = query;
        sqlx_core::query_scalar::query_scalar(
            "select exists (
               select 1 from relay.lanes l
                join relay.leases ls on ls.user_id = l.user_id and ls.lane_id = l.id
                                    and ls.kind = 'lane'
               where l.user_id = $1 and l.crew_id = $2 and l.unregistered_at is null
                 and ($4::uuid is null or l.id <> $4)
                 and ls.state = 'granted'
                 and ls.expires_at > coalesce($3::timestamptz, current_timestamp))",
        )
        .bind(user_id)
        .bind(crew_id)
        .bind(at)
        .bind(except)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_err)
    }
}

#[cfg(test)]
mod disk_free_tests {
    use super::free_on;
    use std::path::{Path, PathBuf};

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn picks_the_deepest_mount_holding_the_path() {
        let disks = [(PathBuf::from("/"), 10 * GIB), (PathBuf::from("/home"), 50 * GIB)];
        assert_eq!(free_on(Path::new("/home/ana"), &disks), Some(50));
    }

    #[test]
    fn falls_back_to_the_root_mount() {
        let disks = [(PathBuf::from("/"), 10 * GIB), (PathBuf::from("/home"), 50 * GIB)];
        assert_eq!(free_on(Path::new("/var/lib"), &disks), Some(10));
    }

    #[test]
    fn no_mount_holding_the_path_is_null() {
        let disks = [(PathBuf::from("/mnt/x"), 10 * GIB)];
        assert_eq!(free_on(Path::new("/home/ana"), &disks), None);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;

    /// Deterministic v7 ids (`01938931-0000-7000-8000-<n>`); the DB's v7
    /// check reads position 15, which is `7` here.
    pub fn v7(n: u32) -> Uuid {
        Uuid::parse_str(&format!("01938931-0000-7000-8000-{n:012x}")).unwrap()
    }

    /// sha256 hex, computed independently of `hash_lane_token` (the stub
    /// under test must agree with this oracle, not with itself).
    pub fn h(token: &str) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(token.as_bytes()))
    }

    /// The fed clock: every lease test pins exact stamps off this instant.
    pub fn t0() -> DateTime<Utc> {
        "2026-11-06T12:00:00Z".parse().unwrap()
    }

    pub fn u1() -> Uuid {
        v7(0xa1)
    }

    pub fn u2() -> Uuid {
        v7(0xa2)
    }

    /// Unique v7 ids for rows the test doesn't name (leases, actions).
    pub fn fxid() -> Uuid {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0x1000);
        v7(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    pub async fn fx_crew(pg: &PgStore, user: Uuid, id: Uuid) {
        sqlx_core::query::query(
            "insert into relay.crews (user_id, id, status) values ($1, $2, 'active')",
        )
        .bind(user)
        .bind(id)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    pub async fn fx_lane(
        pg: &PgStore,
        user: Uuid,
        id: Uuid,
        crew: Uuid,
        code: &str,
        role: &str,
        token: &str,
    ) {
        sqlx_core::query::query(
            "insert into relay.lanes (user_id, id, crew_id, code, role, family, token_hash) \
             values ($1, $2, $3, $4, $5::relay.lane_role, 'claude-code', $6)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(code)
        .bind(role)
        .bind(h(token))
        .execute(pg.pool())
        .await
        .unwrap();
    }

    pub async fn fx_lease(
        pg: &PgStore,
        user: Uuid,
        crew: Uuid,
        lane: Uuid,
        state: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Uuid {
        let id = fxid();
        sqlx_core::query::query(
            "insert into relay.leases (user_id, id, crew_id, lane_id, kind, state, expires_at, granted_at) \
             values ($1, $2, $3, $4, 'lane', $5::relay.lease_state, $6, current_timestamp)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(lane)
        .bind(state)
        .bind(expires_at)
        .execute(pg.pool())
        .await
        .unwrap();
        id
    }

    /// A contributor crew: U1 owns C1 (coordinator A1 + live contributor A2),
    /// U2 owns C3 (coordinator B1). Tokens are `tok-<lane>`.
    pub async fn fx_two_crews(pg: &PgStore) -> (Uuid, Uuid, Uuid, Uuid, Uuid, Uuid) {
        let (c1, c3) = (v7(0xc1), v7(0xc3));
        let (a1, a2, b1) = (v7(0x11), v7(0x12), v7(0x13));
        fx_crew(pg, u1(), c1).await;
        fx_crew(pg, u2(), c3).await;
        fx_lane(pg, u1(), a1, c1, "L1", "coordinator", "tok-a1").await;
        fx_lane(pg, u1(), a2, c1, "L2", "contributor", "tok-a2").await;
        fx_lane(pg, u2(), b1, c3, "L1", "coordinator", "tok-b1").await;
        for lane in [a1, a2, b1] {
            let crew = if lane == b1 { c3 } else { c1 };
            let user = if lane == b1 { u2() } else { u1() };
            fx_lease(pg, user, crew, lane, "granted", Some(t0() + chrono::Duration::seconds(300)))
                .await;
        }
        (c1, c3, a1, a2, b1, u1())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fx_task(
        pg: &PgStore,
        user: Uuid,
        id: Uuid,
        crew: Uuid,
        lane: Option<Uuid>,
        state: &str,
        phase: &str,
        round: i32,
    ) {
        sqlx_core::query::query(
            "insert into relay.tasks (user_id, id, crew_id, repo_key, lane_id, title, phase, state, round) \
             values ($1, $2, $3, 'github.com/o/r', $4, 'T', $5::relay.task_phase, $6::relay.task_state, $7)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(lane)
        .bind(phase)
        .bind(state)
        .bind(round)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    pub struct ActionFx {
        pub(super) task: Option<Uuid>,
        pub(super) lane: Option<Uuid>,
        pub(super) kind: &'static str,
        pub(super) body: Option<&'static str>,
        pub(super) report_md: Option<&'static str>,
        pub(super) props: serde_json::Value,
        pub(super) reply_to: Option<Uuid>,
        pub(super) round: Option<i32>,
        pub(super) phase: Option<&'static str>,
    }

    impl Default for ActionFx {
        fn default() -> Self {
            Self {
                task: None,
                lane: None,
                kind: "message",
                body: None,
                report_md: None,
                props: json!({}),
                reply_to: None,
                round: None,
                phase: None,
            }
        }
    }

    pub async fn fx_action(pg: &PgStore, user: Uuid, crew: Uuid, fx: ActionFx) -> Uuid {
        let id = fxid();
        sqlx_core::query::query(
            "insert into relay.actions (user_id, id, crew_id, task_id, lane_id, kind, round, phase, body_md, report_md, props, reply_to) \
             values ($1, $2, $3, $4, $5, $6::relay.action_kind, $7, $8::relay.task_phase, $9, $10, $11, $12)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(fx.task)
        .bind(fx.lane)
        .bind(fx.kind)
        .bind(fx.round)
        .bind(fx.phase)
        .bind(fx.body)
        .bind(fx.report_md)
        .bind(fx.props)
        .bind(fx.reply_to)
        .execute(pg.pool())
        .await
        .unwrap();
        id
    }

    pub async fn fx_item(
        pg: &PgStore,
        user: Uuid,
        id: Uuid,
        state: &str,
        repo_key: Option<&str>,
        position: Option<i32>,
    ) {
        sqlx_core::query::query(
            "insert into relay.items (user_id, id, repo_key, title, kind, state, position) \
             values ($1, $2, $3, 'Item', 'gap', $4::relay.item_state, $5)",
        )
        .bind(user)
        .bind(id)
        .bind(repo_key)
        .bind(state)
        .bind(position)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    pub async fn count(pg: &PgStore, table: &str) -> i64 {
        sqlx_core::query_scalar::query_scalar::<_, i64>(&format!(
            "select count(*) from relay.{table}"
        ))
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    pub async fn task_state(pg: &PgStore, id: Uuid) -> String {
        sqlx_core::query_scalar::query_scalar::<_, String>(
            "select state::text from relay.tasks where id = $1",
        )
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    pub async fn lane_is_paused(pg: &PgStore, lane: Uuid) -> bool {
        sqlx_core::query_scalar::query_scalar::<_, bool>(
            "select limit_paused_at is not null from relay.lanes where id = $1",
        )
        .bind(lane)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// A live contributor lane `id` with code `code` in `crew`.
    pub async fn fx_live_lane(pg: &PgStore, crew: Uuid, id: Uuid, code: &str) {
        fx_lane(pg, u1(), id, crew, code, "contributor", &format!("tok-{code}")).await;
        fx_lease(pg, u1(), crew, id, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
    }

    // ── report_task ──

    pub fn report_input() -> RelayReportInput {
        RelayReportInput {
            phase: RelayTaskPhase::Tests,
            round: 1,
            partial: false,
            changed: "Wired the header.".into(),
            look_at: Some("app/header".into()),
            flags: None,
            report_md: None,
            base: None,
            branch: None,
            commits: vec![],
            files: vec![],
            gates: vec![],
            telemetry: json!({}),
        }
    }

    pub fn secret_summary() -> String {
        ["gh", "p_"].concat() + &"a".repeat(40)
    }

    // ── claim_next / claim_task / release / checkpoint / limit_resume (queue cutover) ──

    /// `lane_id` gives `task_id` back at `t0()`, with the lane's reason.
    pub fn release(lane_id: Uuid, task_id: Uuid, reason: Option<&str>) -> RelayReleaseInput {
        RelayReleaseInput {
            user_id: u1(),
            lane_id,
            task_id,
            reason: reason.map(str::to_owned),
            now: t0(),
        }
    }

    /// A floating review authored by `author`, with the report that put it
    /// there (a claim hands the report to the reviewer).
    pub async fn fx_floating_review(pg: &PgStore, crew: Uuid, author: Uuid, id: Uuid) {
        fx_task(pg, u1(), id, crew, Some(author), "in_review", "tests", 1).await;
        fx_action(
            pg,
            u1(),
            crew,
            ActionFx {
                task: Some(id),
                lane: Some(author),
                kind: "reported",
                body: Some("Done."),
                round: Some(1),
                phase: Some("tests"),
                ..Default::default()
            },
        )
        .await;
    }

    // ── runs: create, Task 0 approve/reject, unpack, completion (queue cutover) ──

    pub async fn fx_run(pg: &PgStore, user: Uuid, id: Uuid, crew: Uuid, state: &str) {
        sqlx_core::query::query(
            "insert into relay.runs (user_id, id, crew_id, title, goal, state, started_at) \
             values ($1, $2, $3, 'Sprint', 'Ship', $4::relay.run_state, \
                     case when $4 = 'active' then current_timestamp end)",
        )
        .bind(user)
        .bind(id)
        .bind(crew)
        .bind(state)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    /// U1's second crew C2 with a live lane A4 beside C1's A1/A2.
    pub async fn fx_second_crew(pg: &PgStore) -> (Uuid, Uuid) {
        let (c2, a4) = (v7(0xc2), v7(0x1a));
        fx_crew(pg, u1(), c2).await;
        fx_lane(pg, u1(), a4, c2, "L1", "coordinator", "tok-a4").await;
        fx_lease(pg, u1(), c2, a4, "granted", Some(t0() + chrono::Duration::seconds(300))).await;
        (c2, a4)
    }

    // ── submit_review ──

    pub fn review_input() -> RelayReviewInput {
        RelayReviewInput {
            verdict: ReviewVerdict::Approved,
            summary: "Clean.".into(),
            findings: vec![],
            probes: None,
            telemetry: json!({}),
        }
    }

    // ── ask / answer ──

    pub fn ask_input(blocks: Vec<Uuid>) -> RelayAskInput {
        RelayAskInput {
            task_id: None,
            question: "Where does the log live?".into(),
            context: Some("Blocked on this.".into()),
            options: vec![RelayDecisionOption {
                id: "db".into(),
                label: "In the database".into(),
                detail: None,
            }],
            recommended: Some("db".into()),
            response: None,
            blocks,
            asked_of: RelayAskedOf::Person,
        }
    }

    // ── #389: form decisions ──

    pub fn form_response() -> serde_json::Value {
        json!({"schema": {"type": "object", "properties": {
            "path": {"type": "string", "pattern": "^src/", "title": "Path"},
            "count": {"type": "integer", "minimum": 1, "maximum": 5}
        }, "required": ["path"]}})
    }

    /// An in-review task by `author` in `run` (none: no run) whose latest
    /// report names `lane/x`, with the review claimed by `reviewer`.
    pub async fn fx_branched_review(
        pg: &PgStore,
        crew: Uuid,
        author: Uuid,
        reviewer: Uuid,
        task: Uuid,
        run: Option<Uuid>,
    ) {
        fx_task(pg, u1(), task, crew, Some(author), "in_review", "impl", 1).await;
        sqlx_core::query::query(
            "update relay.tasks set run_id = $1, review_claimed_by = $2, review_claimed_at = $3
             where id = $4",
        )
        .bind(run)
        .bind(reviewer)
        .bind(t0())
        .bind(task)
        .execute(pg.pool())
        .await
        .unwrap();
        fx_action(
            pg,
            u1(),
            crew,
            ActionFx {
                task: Some(task),
                lane: Some(author),
                kind: "reported",
                round: Some(1),
                phase: Some("impl"),
                props: json!({"branch": "lane/x"}),
                ..Default::default()
            },
        )
        .await;
    }

    // ── person reads ──

    pub fn no_filter() -> RelayReadFilter {
        RelayReadFilter { workspace_id: None, repo_key: None }
    }

    pub async fn archived_task_state(pg: &PgStore, id: Uuid) -> String {
        sqlx_core::query_scalar::query_scalar::<_, String>(
            "select state::text from relay_archive.tasks where id = $1",
        )
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// Close's first step, held open: the crew row `for update`.
    pub async fn close_holding_crew(
        pg: &PgStore,
        crew: Uuid,
    ) -> sqlx_core::transaction::Transaction<'static, sqlx_postgres::Postgres> {
        let mut close = pg.pool().begin().await.unwrap();
        sqlx_core::query::query("set local lock_timeout = '2s'")
            .execute(&mut *close)
            .await
            .unwrap();
        sqlx_core::query_scalar::query_scalar::<_, String>(
            "select status from relay.crews where user_id = $1 and id = $2 for update",
        )
        .bind(u1())
        .bind(crew)
        .fetch_one(&mut *close)
        .await
        .unwrap();
        close
    }

    /// True once some session in this database waits on a lock.
    pub async fn some_session_waits_on_a_lock(pg: &PgStore) -> bool {
        for _ in 0..100 {
            let waiting: i64 = sqlx_core::query_scalar::query_scalar(
                "select count(*) from pg_locks l join pg_stat_activity a on a.pid = l.pid
                 where not l.granted and a.datname = current_database()",
            )
            .fetch_one(pg.pool())
            .await
            .unwrap();
            if waiting > 0 {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    }

    /// Close's last step: the crew turns closed and the close commits.
    pub async fn close_commits(
        mut close: sqlx_core::transaction::Transaction<'static, sqlx_postgres::Postgres>,
        crew: Uuid,
    ) {
        sqlx_core::query::query(
            "update relay.crews set status = 'closed', completed_at = current_timestamp
             where user_id = $1 and id = $2",
        )
        .bind(u1())
        .bind(crew)
        .execute(&mut *close)
        .await
        .unwrap();
        close.commit().await.unwrap();
    }

    /// A lane transaction held open with `lock_timeout` set, so a lock
    /// cycle surfaces as an error rather than a hang.
    pub async fn lane_tx(
        pg: &PgStore,
    ) -> sqlx_core::transaction::Transaction<'static, sqlx_postgres::Postgres> {
        let mut tx = pg.pool().begin().await.unwrap();
        sqlx_core::query::query("set local lock_timeout = '5s'").execute(&mut *tx).await.unwrap();
        tx
    }

    /// A lane write racing the lane close that releases dead lane `dead`.
    /// Close holds the crew row, then the dead lane, `for update`; the
    /// write starts and must wait; close then releases the lane (its held
    /// task interrupted) and commits. Returns the write's answer. A write
    /// that locked the task before the crew row deadlocks here (40P01).
    /// `write` is the store call, not yet polled: it starts once close holds
    /// its rows and runs alongside the release.
    pub async fn lane_write_racing_a_close<T>(
        pg: &PgStore,
        crew: Uuid,
        dead: Uuid,
        write: impl std::future::Future<Output = Result<T, RelayError>>,
    ) -> Result<T, RelayError> {
        let mut close = close_holding_crew(pg, crew).await;
        sqlx_core::query_scalar::query_scalar::<_, Uuid>(
            "select id from relay.lanes where id = $1 for update",
        )
        .bind(dead)
        .fetch_all(&mut *close)
        .await
        .unwrap();
        let (out, ()) = tokio::join!(write, async move {
            assert!(
                some_session_waits_on_a_lock(pg).await,
                "the lane write never waited on the close"
            );
            let released = PgStore::relay_unregister_tx(&mut close, u1(), crew, dead).await;
            assert!(released.is_ok(), "close deadlocked with the lane write: {released:?}");
            close_commits(close, crew).await;
        });
        out
    }

    /// Another writer's transaction holding task `t`, moved to `state`
    /// (a person's `cancel_run`, a merge), not yet committed.
    pub async fn racer_holding_task(
        pg: &PgStore,
        t: Uuid,
        state: &str,
    ) -> sqlx_core::transaction::Transaction<'static, sqlx_postgres::Postgres> {
        let mut racer = lane_tx(pg).await;
        sqlx_core::query::query(
            "update relay.tasks set state = $1::relay.task_state, blocked_from_state = null,
                    state_changed_at = current_timestamp
             where id = $2",
        )
        .bind(state)
        .bind(t)
        .execute(&mut *racer)
        .await
        .unwrap();
        racer
    }

    /// A write racing another writer that moves task `t` to `state`: the
    /// racer holds the task, the write starts and must wait on it, then
    /// the racer commits. Returns the write's answer. A write that acted
    /// on the state it read before the racer committed overwrites it.
    /// `write` is the store call, not yet polled: it starts once the racer
    /// holds the task and runs alongside the racer's commit.
    pub async fn write_racing_a_task_move<T>(
        pg: &PgStore,
        t: Uuid,
        state: &str,
        write: impl std::future::Future<Output = Result<T, RelayError>>,
    ) -> Result<T, RelayError> {
        let racer = racer_holding_task(pg, t, state).await;
        let (out, ()) = tokio::join!(write, async move {
            assert!(some_session_waits_on_a_lock(pg).await, "the write never waited on the task");
            racer.commit().await.unwrap();
        });
        out
    }

    pub async fn kind_count(pg: &PgStore, t: Uuid, kind: &str) -> i64 {
        sqlx_core::query_scalar::query_scalar(
            "select count(*) from relay.actions where task_id = $1 and kind::text = $2",
        )
        .bind(t)
        .bind(kind)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// An approved agent task `task` on `lane` and its ready gate task
    /// `gate`, as approval mints it. Returns the gate spec.
    pub async fn fx_gate(pg: &PgStore, crew: Uuid, lane: Uuid, task: Uuid, gate: Uuid) -> GateSpec {
        fx_task(pg, u1(), task, crew, Some(lane), "approved", "impl", 1).await;
        let spec = json!({
            "action": "gate", "task_id": task.to_string(), "branch": "lane/x",
            "base_checkout": "/tmp/base", "base_branch": "develop", "verify_cmd": "make test-fast",
        });
        sqlx_core::query::query(
            "insert into relay.tasks
               (user_id, id, crew_id, repo_key, title, phase, state, round, executor, deterministic)
             values ($1, $2, $3, 'github.com/o/r', 'gate: T', 'impl'::relay.task_phase,
                     'ready'::relay.task_state, 1, 'broker'::relay.task_executor, $4)",
        )
        .bind(u1())
        .bind(gate)
        .bind(crew)
        .bind(&spec)
        .execute(pg.pool())
        .await
        .unwrap();
        GateSpec::parse(&spec).unwrap()
    }
}
