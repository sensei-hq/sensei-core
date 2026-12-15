# 札 · Workspace window · Tickets

**Segment:** 04 · The workspace window
**Route:** `/workspace/[id]/tickets` (was `/sprints` before 2026-10-22: tickets first, sprint a filter)
**Source mockup:** none. Layout follows the workspace window's list + detail screens
(Sessions); numbers follow the Sessions digest's formatters.
**App files:**
- `app/src/routes/(workspace)/workspace/[id]/tickets/+page.svelte`
- `tickets-state.svelte.ts` (state, words, actions) and `TicketsScreen.svelte` (template)
- the sidebar entry `{ id: 'tickets', kanji: '札', label: 'Tickets' }` in
  `workspace-sidebar-view.ts` `SECTIONS`, after `impact` and before `delivery` (Delivery Metrics)
- `app/src/lib/api.ts` wrappers: `tryListTrackers`, `tryListSprints`, `tryListTrackerTasks`,
  `tryGetBacklog`, `tryListBacklogTasks`, `tryGetTrackerTask`, `tryListUnlinkedSessions`,
  `tryGetReasonCodes` (SDLC figures, below)

**Daemon contract:** [`spec/daemon/tracker-jira-linkage.md`](../daemon/tracker-jira-linkage.md)
R7 (usage), R8 (per board: `GET …/trackers/{tracker}/sprints`, `…/tasks[?sprint=|?backlog=true]`,
`…/backlog`, `…/sessions/unlinked?sprint=`; workspace-wide: `…/tracker-tasks/{key}`).

## Lanes side by side (D40, 2026-10-22; tickets first, merged 2026-10-23)

This section overrides the single-board text below (spec `docs/spec/tracker-levels.md`, Q3).

- The screen reads `GET …/trackers` and shows **one lane per `level = sprint` board**, side by side
  (`section[data-lane=<tracker id>]`, labelled "<board> tickets"), in the order the daemon lists them.
  Epic and task boards have no lane.
- Each lane is the tickets-first list below — its own sprint filter (All tickets / that board's
  sprints / that board's Backlog), AI-only switch, count line, usage strip and ticket table — read
  from that board's routes.
- With one lane the header title is the board's name and the lane has no heading; with several, the
  header says "Tickets" and each lane is headed by its board.
- A ticket opens over the lanes; **Back** names where it returns: "Back to Sprint 13", or with several
  lanes "Back to Mobile Scrum · Sprint 13".
- **No sprint board** (none, or only epic/task boards) is the not-connected state: "This workspace has
  no sprint board connected." with the link to Integrations. **Any lane's read failing** (its sprints
  or its backlog) is the daemon-error state; a lane is never silently missing.

## SDLC figures (spec `docs/spec/daemon/tracker-sdlc-metrics.md` S6, S8; 2026-10-31)

The daemon puts `sdlc` on each ticket and sprint and `sdlc_project` on each board. Every
`null` figure carries a reason code in `sdlc.reasons`. The screen shows the code's
`summary` from `GET /api/reason-codes/sdlc_metrics`, read with the boards in `load()`.
**A failed vocabulary read is the daemon-error state**, so a bare code is never shown. A
code the vocabulary lacks is a vocabulary fault and shows "Reason not recognised", never "—"
or the code. "—" is only for a null with no reason at all.

- **Ticket detail → "SDLC"** (`data-section="sdlc"`), after the Time line, in five rows
  (`data-sdlc-row=cost|defects|timing|phases|rework`). Each figure is a label and a value
  (`data-sdlc=<key>`), or the reason's summary when the value is null:
  - **Cost:** AI token cost (`ai_token_cost`), cost per prompt cycle, effort cost; `$1.50`.
  - **Defects:** compile, test, review, escaped task. With `runs_unknown > 0`, all four show
    "≥ n", because they are lower bounds (S6). An unknown run can hide a build or test
    failure, an escaped task defect needs one, and review defects include escapes. The row
    then ends with "n runs with unknown outcome".
  - **Timing:** execution time (wall) and lead time (hours as `compactDuration`); on hold (minutes,
    with "×n" holds); on-hold ratio (`33%`).
  - **Phases** (`docs/spec/daemon/ticket-phase-inference.md` P8): analyze, plan, execute
    (worked) and review (after submission), as minutes. The row's note is the evidence:
    one clause per boundary after analyze (`plan from openspec-ff-change 12:34`, `plan
    skipped (/sensei:plan came after execute began)`), then the ticket's link sources
    (`links: 1 branch, 2 prompt`). No note when there are no boundaries.
  - **Rework:** rework time, rework cycles, post-review rework (`12%`).
- **No lane header row.** Each sprint's and board's own figures moved to Delivery Metrics
  (`docs/spec/daemon/tracker-delivery-metrics.md` D2, B3, 2026-11-04); a lane shows no
  `[data-sdlc-lane]`.
- **A link opens one ticket:** `/workspace/[id]/tickets?board=<tracker id>&ticket=<key>` opens
  that ticket after load, from its board's lane (else the first lane); Back names that lane. An
  unknown key shows the ticket error. Delivery Metrics' ticket rows link here.
- Percents round to a whole number and points to one decimal. A real `0` shows as `0%`,
  `0 pts` or `0`; it is never confused with a null.

## Purpose

The day-to-day view of the project's tracker: **which sprint, which tickets, and how
much active AI time and how many tokens went into each**, from AI sessions linked to
tickets by key (R6). Connecting the board is the Integrations screen's job; this screen
only reads.

**Eyebrow:** `札 · TICKETS`. **Header:** the board name (`board_name`, else
`board #<board_ref>`). **Sub-line:** "Active AI time and tokens per ticket and sprint,
from AI sessions whose branch or prompt names the ticket. Read from the connected
tracker. On tickets assigned to you, sensei writes these numbers back, as set on
Integrations." (Superseded 2026-10-26 by tracker-metrics-writeback W-UI, 2026-11-07
by `tracker-gitlab.md`, which made the copy kind-neutral, and 2026-11-14 by
`tracker-forge-comment-writeback.md`, which dropped "Jira" because every tracker kind
writes the comment; the screen itself still calls no write route.)

## States

**Loading.** "Reading tickets…".

**Not connected** (`GET …/sprints` → 404 `not_connected`): "This workspace has no sprint board
connected." and a link **Connect one in Integrations** → `/workspace/[id]/integrations`.
Never shown for a failed read.

**Daemon error** (any other failure, including the daemon not answering): the mapped
message (same words as the Integrations screen's table; one shared mapping) and **Retry**.

**Ready.** One column: a toolbar, an optional usage strip, the ticket table.

1. **Toolbar.**
   - **Sprint filter** — a type-to-search `Select` (rokkit, `filterable`), labelled
     "Sprint": **All tickets** (default), each sprint newest first as "<name> · <state>",
     then **Backlog · N tickets** (from `GET …/backlog`).
   - **Only tickets with AI sessions** — a labelled switch, off by default.
   - A count line: "N tickets", or with the switch on "M of N tickets has AI sessions".
2. **Usage strip** — only when a sprint or the Backlog is chosen (All tickets has none):
   - a sprint with a window: "N sessions in this sprint's window", then three parts —
     **Linked to this sprint**, **Linked to other tickets**, **Not linked** — each with
     sessions, **active AI time**, fresh tokens; **Not linked** is a button when > 0 and
     opens those sessions, each linking to the replay. Without a window, one line:
     `not_started` → "Not started. Usage counts from the sprint's start."; `no_dates` →
     "The tracker has no dates for this sprint, so its sessions can't be placed in it." (an
     undated GitLab milestone reads this too). Never zeros.
   - the Backlog: "N tickets in no sprint", then one part — **Linked to backlog
     tickets** — all-time (the backlog has no window), each session once.
3. **Ticket table** (`GET …/tracker-tasks`, `?sprint=<id>`, or `?backlog=true`): ticket
   (key above its summary) · **sprint** (its current sprint, or "Backlog") · status ·
   sessions (branch/prompt) · active AI time · cycle time · fresh tokens · out tokens ·
   cost. Rows are
   buttons that open the ticket. **Shared note** under it when any ticket's
   `usage.shared > 0`: "A session linked to several tickets counts in full for each; the
   sprint total counts it once."
4. **Ticket detail** (replaces the table; **Back to <filter>** returns): key, summary,
   status, the usage strip for the ticket, a **Time** line (active AI time split as
   "Claude 30m · you 10m", session time, and cycle time with its first and last dates:
   "2d… · Mon 10:00 → Wed 17:20"), **By repository** (name, sessions, active AI
   time, fresh tokens), and **Sessions** (started, the links as text — "branch", "prompt
   ×2" — and the key as written when it differs from the ticket's current key: "as
   AUTH-420"), each linking to the session replay.

## Numbers

- Active AI time: `compactDuration(activeMinutes(active_secs))` ("1h 04m"); tokens:
  `compactTokens`; cost: `$1.50`. An unknown value is "—", never `0`. The column header
  says **active AI time**, never "hours" or "time spent".
- Claude / you: `claude_secs` / `user_secs`, formatted like active AI time; they add up
  to it. Session time: `wall_secs`, the sessions' clock time, idle inside them included.
- Cycle time: `durationMinutes(first_at, last_at)` through `compactDuration` ("55h 20m"),
  from the first linked session's start to the last one's end; "—" when `last_at` is
  `null`.
- A sprint's total is its own `linked_sprint` usage, never a sum of its tickets (shared
  sessions would count twice).
- `tokens_in` is not shown.

## Done gate

1. Sidebar shows **Tickets** (札) between Impact and Delivery Metrics; the route renders.
2. A connected project lists every ticket first, each naming its sprint (or Backlog);
   the sprint filter offers All tickets, each sprint and Backlog, searchable by typing;
   choosing one loads its tickets and its usage strip; the AI-only switch narrows the list.
3. A project without a tracker shows the not-connected state with the Integrations link;
   a failed read shows the daemon error with Retry, never the not-connected state.
4. A future sprint shows "Not started…" and no zeros; a sprint without dates shows the
   `no_dates` line.
5. Every unknown number renders "—"; a genuinely zero session count renders `0`.
6. A ticket opens to its by-repository breakdown and its sessions, each linking to the
   replay; a session that wrote an old key shows "as <old key>".
6b. The Backlog filter lists exactly the tickets no sprint has (a discovered backlog ticket appears there at once); its total counts a session once.
7. a11y: the filter and the switch are labelled; ticket rows are buttons with names; axe
   finds no serious/critical violations in the four states.
8. A ticket row shows its cycle time; its detail shows Claude / you adding up to the
   active AI time, the session time, and the cycle time with its first and last dates.
   A ticket whose sessions have no hook events shows "—" for each, never `0m`.
9. **SDLC.**
   - A ticket's detail shows the five SDLC rows, `phases` after `timing`. For a fixture, the
     Phases row shows four labelled values and the evidence note per P8's clause tables,
     including a clamped clause and a cross-day time. A null figure shows its reason's summary
     (e.g. `no_sessions` → its summary text), never `0`, a bare code or "null".
   - With `runs_unknown = 2`, each of the four defect counts shows "≥ n" (`compile_defects = 1`
     shows "≥ 1") and the row says "2 runs with unknown outcome". With `runs_unknown = 0`,
     there is no "≥" and no note.
   - No lane shows an SDLC row (moved to Delivery Metrics).
   - On a GitLab or GitHub board, a ticket's estimate shows the summary of
     `unsupported_by_tracker` ("Not available from this tracker"), never `history_pending`
     or `not_synced` (`tracker-gitlab.md` §G8, `tracker-github.md` §H6).
   - `?board=t-1&ticket=AUTH-2` opens AUTH-2 with "Back to …"; an unknown key shows the
     ticket error.
   - The reason vocabulary failing to load is the daemon-error state with Retry.
   - Tests: state spec and component spec.

## Wrong gate

- "Not connected" shown because a read failed.
- A `0` (or `0m`, `$0.00`) for a value the daemon reported as `null`.
- A sprint total computed by adding its tickets.
- "hours" or "time spent" without "active AI time".
- A cycle time computed by adding session times, or session time by adding active times.
- Any assignee, author or other person attribute shown. (`assigned_to_me` and the write-back state are not person data; showing them is allowed.)
- Any request that changes the tracker, or any write route called from this screen.
- "Jira" named for a GitLab or GitHub board's sprints or tickets.
- An SDLC figure shown as `0`, `0%` or "—" when the daemon gave a reason. A reason shown
  as its raw code. A defect count without "≥" while runs are unknown. A sprint or board SDLC row on this screen.
- The Phases row shows four numbers with no evidence note.

## Related

- Connection: [`project-integrations.md`](workspace-integrations.md)
- Daemon: [`spec/daemon/tracker-jira-linkage.md`](../daemon/tracker-jira-linkage.md)
