//! Periodic-task timing, in one place.
//!
//! Twelve long-lived tasks in this daemon wake on an interval, and every one of
//! them used to build its own ticker, with eight carrying a byte-identical
//! `parse_interval`. That duplication is gone: the cadence now lives in
//! `sensei.schedules`, and `run_scheduled` is the one loop they all share.
//!
//! That is the *timing* concern, and it is genuinely the same everywhere. What
//! is NOT the same is what each task decides to do when it wakes: the analyzer
//! carries a watermark across ticks, the library updater dedupes across
//! libraries, reconcile overlap-guards on a specific `TaskKind`. Those are real
//! code, not configuration, so this module deliberately owns only the clock and
//! leaves the decision to the caller.
//!
//! The name is the point too: a scheduler is not a per-task thing. Nothing here
//! is named after a task, and modules that use it are named for what they
//! decide — `dojo_sync`, not `dojo_sync_scheduler`.

use std::time::Duration;

use sensei_foundation::{
    DB_RESTART_PROBE_EVERY_SECS, DB_RESTART_PROBE_TIMEOUT_SECS, SCHEDULE_BOOKKEEPING_TIMEOUT_SECS,
};
use sensei_model::model::task::schedule::poll_secs;
use sensei_store::pg_store::PgStore;

/// Build a ticker for an already-resolved interval.
/// Every ticker fires immediately and then every `secs`.
///
/// There used to be a `FirstTick` choice, for the activity pruner's deliberate
/// refusal to run at boot. Deferring a worker's FIRST RUN turned out to be a
/// SCHEDULE concern rather than a poll one — the poll is capped at 60s, so
/// skipping one poll would delay by a minute, not by the interval the pruner
/// needs. `PgStore::defer_schedule_start` does it properly, and this parameter
/// had no callers left.
pub fn ticker(secs: u64) -> tokio::time::Interval {
    let mut t = tokio::time::interval(Duration::from_secs(secs));
    // A missed tick must not cause a burst of catch-up ticks. Every caller here
    // is idempotent-per-tick (a pruner, a re-scan, a metrics wave), so catching
    // up buys nothing and a stalled machine would wake to a thundering herd.
    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    t
}

/// The wake-up clock of one scheduled worker, which FOLLOWS its stored cadence.
///
/// The poll is derived from `interval_secs` ([`poll_secs`]), and deriving it once
/// at boot is not enough: a worker seeded hourly polls every 60s, so a user
/// shortening it to 15s would keep waking once a minute — running on a cadence
/// neither the endpoint nor the listing admits to — until the daemon restarted.
/// Following the row is what makes the re-read each poll worth anything.
///
/// Rebuilt only on CHANGE. A fresh ticker fires immediately, so rebuilding every
/// poll would turn the loop into a spin that re-reads the schedule as fast as the
/// database can answer.
struct Poll {
    secs: u64,
    ticker: tokio::time::Interval,
}

impl Poll {
    fn new(secs: u64) -> Self {
        Self { secs, ticker: ticker(secs) }
    }

    async fn tick(&mut self) {
        self.ticker.tick().await;
    }

    /// Adopt the cadence of the row just read. `true` when the clock was rebuilt,
    /// which also means the next tick fires at once.
    fn follow(&mut self, interval_secs: u32) -> bool {
        let secs = poll_secs(interval_secs);
        if secs == self.secs {
            return false;
        }
        *self = Self::new(secs);
        true
    }
}

/// Run `tick` on the schedule stored for `name`, forever.
///
/// The whole loop for a scheduled worker: wake on the poll cadence, re-read the
/// schedule, ask [`schedule::should_run`], and either run the tick and record
/// the outcome or skip with a reason. Each worker keeps its own `tick` — what to
/// do is code; when to do it is data.
///
/// The schedule is re-read EVERY poll, not cached at startup, and the poll
/// itself follows the cadence it reads ([`Poll::follow`]), so a user changing a
/// cadence or disabling a worker takes effect without restarting the daemon —
/// within one poll of the OLD cadence, at most a minute. That is the whole point
/// of making it editable.
///
/// A skip is logged at debug with its reason rather than silently: "why has this
/// not run?" has four different answers and only some are settings a user can
/// act on.
pub async fn run_scheduled<F, Fut>(
    pg: std::sync::Arc<PgStore>,
    name: &'static str,
    notifier: std::sync::Arc<dyn crate::notifications::Notifier>,
    tick: F,
) where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    run_scheduled_inner(pg, name, false, notifier, tick).await
}

/// As [`run_scheduled`], but a never-run worker waits a full interval before its
/// first pass instead of firing at boot.
///
/// For workers whose whole point is not to run at startup — the activity pruner
/// must not reclaim sessions while capture is still re-materialising them.
pub async fn run_scheduled_deferred<F, Fut>(
    pg: std::sync::Arc<PgStore>,
    name: &'static str,
    notifier: std::sync::Arc<dyn crate::notifications::Notifier>,
    tick: F,
) where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    run_scheduled_inner(pg, name, true, notifier, tick).await
}

/// The proactive notification for a failed scheduled pass: Warn naming the
/// worker, the reason, and the way back to the center.
///
/// Pure so the wording is pinned without a loop or a desktop.
pub fn schedule_failure_note(
    name: &str,
    error: &str,
) -> (crate::notifications::NotifyLevel, String, String) {
    (
        crate::notifications::NotifyLevel::Warn,
        format!("scheduled pass failed: {name}"),
        format!("{error} See Operations → Schedules."),
    )
}

async fn run_scheduled_inner<F, Fut>(
    pg: std::sync::Arc<PgStore>,
    name: &'static str,
    defer_first: bool,
    notifier: std::sync::Arc<dyn crate::notifications::Notifier>,
    tick: F,
) where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    use sensei_model::model::task::schedule::{Skip, should_run};

    // Poll cadence comes from the schedule, but a missing row must not stop the
    // loop from ever looking again — the row may be seeded by a later deploy.
    if defer_first && let Err(e) = bookkeeping(pg.defer_schedule_start(name)).await {
        tracing::warn!(worker = name, error = %e, "scheduled: could not defer the first run");
    }
    // Nothing of this worker runs yet in this process; a `running_since` left
    // by the last one would read as a pass in progress (#283).
    if let Err(e) = bookkeeping(pg.clear_schedule_running(name)).await {
        tracing::warn!(worker = name, error = %e, "scheduled: could not clear a stale pass");
    }
    let initial = bookkeeping(pg.load_schedule(name)).await.ok().flatten();
    let mut poll = Poll::new(initial.as_ref().map_or(60, |s| poll_secs(s.interval_secs)));
    // Last skip reason written to the row: skips are recorded only when the
    // reason CHANGES, so a worker skipping every minute does not write its
    // row every minute.
    let mut last_skip: Option<String> = initial.as_ref().and_then(|s| s.last_skip_reason.clone());

    loop {
        poll.tick().await;

        let Some(stored) = bookkeeping(pg.load_schedule(name)).await.ok().flatten() else {
            tracing::debug!(worker = name, reason = ?Skip::Unscheduled, "scheduled: skipped");
            // No row to write to — the Unscheduled reason names exactly that.
            continue;
        };
        // Before the due-check, so a shortened cadence starts applying on the
        // very poll that notices it — and a worker that had no row at boot
        // stops polling on the fallback minute once one appears.
        if poll.follow(stored.interval_secs) {
            tracing::debug!(
                worker = name,
                poll_secs = poll.secs,
                "scheduled: poll cadence changed"
            );
        }
        let now_utc = chrono::Utc::now();
        let now_local = chrono::Local::now().naive_local();

        if let Err(skip) = should_run(&stored.rules(), now_local, now_utc, stored.last_run_at) {
            tracing::debug!(worker = name, reason = ?skip, "scheduled: skipped");
            if last_skip.as_deref() != Some(skip.as_str()) {
                match bookkeeping(pg.mark_schedule_skip(name, skip.as_str())).await {
                    Ok(()) => last_skip = Some(skip.as_str().to_string()),
                    Err(e) => tracing::warn!(
                        worker = name, error = %e,
                        "scheduled: could not record the skip"
                    ),
                }
            }
            continue;
        }

        if let Err(e) = bookkeeping(pg.mark_schedule_started(name)).await {
            tracing::warn!(worker = name, error = %e, "scheduled: could not record the start");
        }
        let overrun = |after: Duration| {
            let pg = pg.clone();
            async move {
                let msg = format!("still running after {}s", after.as_secs());
                tracing::warn!(worker = name, "scheduled: {msg}");
                if let Err(e) = bookkeeping(pg.mark_schedule_overrun(name, &msg)).await {
                    tracing::warn!(worker = name, error = %e, "scheduled: could not record the overrun");
                }
            }
        };
        let restarted = async {
            db_restarted(|| probe_server_start(&pg), restart_probe_every(), pg.last_server_start())
                .await;
        };
        let started = std::time::Instant::now();
        let (outcome, duration_ms) = match watch_pass(
            run_pass(name, &tick),
            pass_limit(stored.interval_secs),
            overrun,
            restarted,
        )
        .await
        {
            Ok(ran) => ran,
            Err(Abandoned) => (Err(ABANDONED_ON_RESTART.to_string()), elapsed_ms(started)),
        };
        if let Err(e) = &outcome {
            tracing::warn!(worker = name, error = %e, "scheduled: tick failed");
            // Proactive notify for the failed pass — the overnight failure is
            // waiting in the morning, with the way back.
            let (level, title, body) = schedule_failure_note(name, e);
            notifier.notify(level, &title, &body);
        }
        if let Err(e) = bookkeeping(pg.mark_schedule_run(name, outcome, duration_ms)).await {
            // Non-fatal: the work happened; only the bookkeeping failed. Dying
            // here would stop a healthy worker over a write to a status column.
            tracing::warn!(worker = name, error = %e, "scheduled: could not record the run");
        }
    }
}

/// One of the loop's own bookkeeping statements (read the schedule, record a
/// start, skip, overrun or run), given up after
/// [`SCHEDULE_BOOKKEEPING_TIMEOUT_SECS`].
///
/// Each is a single short statement, so a fixed bound is safe here, unlike for
/// the pass itself. Without one, a statement stranded on a vanished server
/// (#35) would hang this worker's loop forever, outside the pass's restart
/// guard.
async fn bookkeeping<T>(
    statement: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let bound = Duration::from_secs(SCHEDULE_BOOKKEEPING_TIMEOUT_SECS);
    match tokio::time::timeout(bound, statement).await {
        Ok(answer) => answer,
        Err(_) => Err(format!("the database did not answer within {}s", bound.as_secs())),
    }
}

/// Run one scheduled pass inside a `scheduled{worker="<name>"}` span, so every
/// line the worker logs during it carries its name — the daemon's compact file
/// log prints span fields on each line, which is what [`log_tail`] filters on
/// (#96). Returns the outcome and how long the pass took.
pub async fn run_pass<F, Fut>(name: &str, tick: &F) -> (Result<(), String>, u64)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    use tracing::Instrument;
    let started = std::time::Instant::now();
    let outcome = tick().instrument(tracing::info_span!("scheduled", worker = name)).await;
    (outcome, elapsed_ms(started))
}

/// Milliseconds since `started`, saturating: a pass that somehow ran past
/// `u64::MAX` ms is recorded at the ceiling rather than wrapping.
fn elapsed_ms(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// How long one pass may run before it is recorded as overrunning (#283).
///
/// The question is "stuck?", not "slow?": the worker's own interval, but never
/// under half an hour (a 15 s worker is not stuck at 16 s) and never over two
/// hours (a daily worker blocked on a keychain prompt must not take a day to
/// say so).
pub fn pass_limit(interval_secs: u32) -> Duration {
    Duration::from_secs(u64::from(interval_secs).clamp(30 * 60, 2 * 60 * 60))
}

/// A pass given up on because the database restarted under it (#35).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abandoned;

/// What a scheduled pass records when it was [`Abandoned`].
pub const ABANDONED_ON_RESTART: &str =
    "abandoned: the database restarted while this pass was running";

/// Await `pass`; if it is still running after `limit`, call `on_overrun` once
/// with that limit and keep waiting — until `restarted` resolves, which
/// abandons the pass.
///
/// An overrun alone does NOT cancel the pass. A pass stuck in a
/// `spawn_blocking` keychain read cannot be stopped by dropping its future —
/// the thread stays blocked — so cancelling would only let the next poll start
/// a second read beside it (#283). The loop stays sequential; the overrun is
/// recorded so the stall is visible.
///
/// A database restart is different (#35): every statement the pass had in
/// flight went down with the old server and will never answer — after a host
/// sleep the VM's port forward keeps the socket open, so nothing errors either.
/// Waiting on would hold the pass, and its pool slots, forever.
pub async fn watch_pass<P, O, OFut, R>(
    pass: P,
    limit: Duration,
    on_overrun: O,
    restarted: R,
) -> Result<P::Output, Abandoned>
where
    P: std::future::Future,
    O: FnOnce(Duration) -> OFut,
    OFut: std::future::Future<Output = ()>,
    R: std::future::Future<Output = ()>,
{
    tokio::pin!(pass);
    tokio::pin!(restarted);
    tokio::select! {
        out = &mut pass => return Ok(out),
        () = &mut restarted => return Err(Abandoned),
        () = tokio::time::sleep(limit) => {}
    }
    on_overrun(limit).await;
    tokio::select! {
        out = &mut pass => Ok(out),
        () = &mut restarted => Err(Abandoned),
    }
}

/// Resolve with the new start time once the database server's changes:
/// `probe` is asked at once, then every `every`, and compared with `known`.
///
/// `known` is a start time already read elsewhere (by any earlier probe); with
/// none, the first successful probe is the baseline, and a restart before it
/// goes unseen. A CHANGED answer, not a later one: the server's clock is a
/// VM's, so comparing it with the host's would be a clock comparison across
/// machines. A failed probe is no answer — the server may be slow or briefly
/// away.
pub async fn db_restarted<F, Fut, T, E>(mut probe: F, every: Duration, known: Option<T>) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    T: PartialEq + std::fmt::Debug,
    E: std::fmt::Display,
{
    let mut baseline = known;
    loop {
        match (probe().await, &baseline) {
            (Ok(now), None) => baseline = Some(now),
            (Ok(now), Some(was)) if now != *was => {
                tracing::warn!(was = ?was, now = ?now, "the database server restarted");
                return now;
            }
            (Ok(_), Some(_)) => {}
            (Err(e), _) => tracing::debug!(error = %e, "restart probe: no answer"),
        }
        tokio::time::sleep(every).await;
    }
}

/// Count database restarts into `tx`, forever: each one bumps the count, then
/// the new start time becomes the baseline for the next ([`db_restarted`]).
///
/// The daemon-wide form of the ticker's per-pass signal: anything that waits
/// on the database (an HTTP request) subscribes and gives up when the count
/// moves. Ends only when every receiver is gone.
pub async fn watch_restarts<F, Fut, T, E>(
    mut probe: F,
    every: Duration,
    tx: tokio::sync::watch::Sender<u64>,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    T: PartialEq + std::fmt::Debug,
    E: std::fmt::Display,
{
    let mut known = None;
    loop {
        tokio::select! {
            now = db_restarted(&mut probe, every, known.take()) => {
                known = Some(now);
                tx.send_modify(|n| *n += 1);
            }
            () = tx.closed() => return,
        }
    }
}

/// [`watch_restarts`] against `pg`'s server, on the daemon's probe cadence.
pub async fn watch_db_restarts(pg: std::sync::Arc<PgStore>, tx: tokio::sync::watch::Sender<u64>) {
    watch_restarts(|| probe_server_start(&pg), restart_probe_every(), tx).await
}

/// One restart probe: when `pg`'s server started, within the probe's bound.
fn probe_server_start(
    pg: &PgStore,
) -> impl std::future::Future<Output = Result<chrono::DateTime<chrono::Utc>, sqlx_core::Error>> + '_
{
    pg.server_started_at(Duration::from_secs(DB_RESTART_PROBE_TIMEOUT_SECS))
}

fn restart_probe_every() -> Duration {
    Duration::from_secs(DB_RESTART_PROBE_EVERY_SECS)
}

/// The last `n` log lines of one worker: those tagged `worker="<name>"`. The
/// closing quote bounds the name, so `dojo_sync` never matches `dojo_sync_v2`.
pub fn log_tail<S: AsRef<str>>(
    lines: impl Iterator<Item = S>,
    worker: &str,
    n: usize,
) -> Vec<String> {
    let needle = format!("worker=\"{worker}\"");
    let mut kept = std::collections::VecDeque::with_capacity(n);
    for line in lines.filter(|l| l.as_ref().contains(&needle)) {
        if kept.len() == n {
            kept.pop_front();
        }
        kept.push_back(line.as_ref().to_string());
    }
    kept.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #96: a worker's log tail is the lines its passes logged, tagged
    /// `worker="<name>"` — the exact name, so `dojo_sync` never pulls in a
    /// `dojo_sync_v2`'s lines.
    #[test]
    fn a_log_tail_keeps_the_last_lines_of_that_worker_only() {
        let lines = [
            r#"INFO scheduled: a: one worker="dojo_sync""#,
            r#"INFO scheduled: b: other worker="metrics""#,
            r#"WARN scheduled: a: two worker="dojo_sync""#,
            r#"INFO scheduled: a: lookalike worker="dojo_sync_v2""#,
            r#"WARN ticker: three worker="dojo_sync" error=x"#,
        ];
        assert_eq!(
            log_tail(lines.iter().copied(), "dojo_sync", 2),
            vec![lines[2].to_string(), lines[4].to_string()]
        );
    }

    /// A line a worker logs DURING its pass carries the tag — through the same
    /// compact format the daemon's file log uses — so the tail sees what the
    /// worker said, not only the ticker's own lines.
    #[tokio::test]
    async fn a_pass_tags_what_the_worker_logs_with_its_name() {
        use tracing_subscriber::layer::SubscriberExt;
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let sink = buf.clone();
        let layer = tracing_subscriber::fmt::layer()
            .compact()
            .with_ansi(false)
            .with_writer(move || Capture(sink.clone()));
        let subscriber = tracing_subscriber::registry().with(layer);
        let _guard = tracing::subscriber::set_default(subscriber);

        let _ = run_pass("dojo_sync", &|| async {
            tracing::warn!("persona skipped");
            Ok::<(), String>(())
        })
        .await;

        let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let line = out.lines().find(|l| l.contains("persona skipped")).expect("logged");
        assert!(line.contains(r#"worker="dojo_sync""#), "untagged: {line}");
    }

    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// #283: the limit is about STUCK, not slow — the interval, but never under
    /// half an hour (a 15 s worker is not stuck at 16 s) nor over two hours (a
    /// daily worker blocked on a prompt must not wait a day to say so).
    #[test]
    fn a_pass_limit_is_the_interval_within_half_an_hour_and_two_hours() {
        assert_eq!(pass_limit(15), Duration::from_secs(1800));
        assert_eq!(pass_limit(3600), Duration::from_secs(3600));
        assert_eq!(pass_limit(86_400), Duration::from_secs(7200));
    }

    /// #283: a pass still running at its limit is reported ONCE, and is not
    /// cancelled — its own outcome is still what the pass returns, so a blocked
    /// keychain read is never abandoned and re-issued beside itself.
    #[tokio::test(start_paused = true)]
    async fn an_overrunning_pass_is_reported_once_and_still_finishes() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let out = watch_pass(
            async {
                tokio::time::sleep(Duration::from_secs(250)).await;
                "finished"
            },
            Duration::from_secs(100),
            move |after| async move { log.lock().unwrap().push(after) },
            std::future::pending::<()>(),
        )
        .await;
        assert_eq!(out, Ok("finished"));
        assert_eq!(*seen.lock().unwrap(), vec![Duration::from_secs(100)]);
    }

    /// #35: a pass whose database restarted under it is abandoned — its
    /// statement went down with the old server and can never answer — and the
    /// overrun is not reported for a pass that is no longer being waited on.
    #[tokio::test(start_paused = true)]
    async fn a_pass_is_abandoned_when_its_database_restarts() {
        let overran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = overran.clone();
        let out = watch_pass(
            std::future::pending::<&str>(),
            Duration::from_secs(100),
            move |_| async move { flag.store(true, std::sync::atomic::Ordering::SeqCst) },
            tokio::time::sleep(Duration::from_secs(60)),
        )
        .await;
        assert_eq!(out, Err(Abandoned));
        assert!(!overran.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// The restart signal also cuts a pass that has ALREADY overrun: the stuck
    /// statement is what makes it overrun, and the restart is what frees it.
    #[tokio::test(start_paused = true)]
    async fn an_overrunning_pass_is_still_abandoned_on_a_restart() {
        let out = watch_pass(
            std::future::pending::<&str>(),
            Duration::from_secs(100),
            |_| async {},
            tokio::time::sleep(Duration::from_secs(300)),
        )
        .await;
        assert_eq!(out, Err(Abandoned));
    }

    fn probes(
        answers: Vec<Result<u32, &'static str>>,
    ) -> (
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        impl FnMut() -> std::future::Ready<Result<u32, &'static str>>,
    ) {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let mut answers = answers.into_iter();
        let probe = move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(answers.next().unwrap_or(Ok(0)))
        };
        (asked, probe)
    }

    /// The first answer is the baseline; the first DIFFERENT answer is the
    /// restart. Equality, not order: the server's clock is a VM's, so "later
    /// than the host's" would be a clock comparison across two machines.
    #[tokio::test(start_paused = true)]
    async fn a_restart_is_a_changed_start_time() {
        let (asked, probe) = probes(vec![Ok(7), Ok(7), Ok(7), Ok(9)]);
        let t0 = tokio::time::Instant::now();
        db_restarted(probe, Duration::from_secs(60), None).await;
        assert_eq!(
            t0.elapsed(),
            Duration::from_secs(180),
            "baseline, then three checks a minute apart"
        );
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 4);
    }

    /// A failed probe is not a restart (the server may be slow or briefly
    /// away), and a baseline that could not be read is read again before any
    /// comparison is made.
    #[tokio::test(start_paused = true)]
    async fn a_failed_probe_is_not_a_restart() {
        let (_, probe) = probes(vec![Err("down"), Ok(7), Err("down"), Ok(7), Ok(8)]);
        let t0 = tokio::time::Instant::now();
        db_restarted(probe, Duration::from_secs(60), None).await;
        assert_eq!(t0.elapsed(), Duration::from_secs(240));
    }

    /// The daemon-wide watch counts EVERY restart, re-baselining after each,
    /// so a listener subscribed after the first still hears the second.
    #[tokio::test(start_paused = true)]
    async fn the_restart_watch_counts_each_restart() {
        // Steady at 3 afterwards, so no third restart races the second read.
        let mut answers = vec![Ok(1), Ok(1), Ok(2), Ok(2), Ok(2)];
        answers.extend(std::iter::repeat_n(Ok(3), 1000));
        let (_, probe) = probes(answers);
        let (tx, mut rx) = tokio::sync::watch::channel(0u64);
        tokio::spawn(watch_restarts(probe, Duration::from_secs(60), tx));
        rx.changed().await.expect("the watch is alive");
        assert_eq!(*rx.borrow_and_update(), 1);
        rx.changed().await.expect("the watch is alive");
        assert_eq!(*rx.borrow_and_update(), 2);
    }

    /// A start time already known (read by any earlier probe) is the
    /// baseline, so a pass whose own first probe fails still sees a restart
    /// that happens while it runs — and reports the new start time.
    #[tokio::test(start_paused = true)]
    async fn a_known_start_time_is_the_baseline_when_the_first_probe_fails() {
        let (_, probe) = probes(vec![Err("too many clients"), Ok(9)]);
        let waited = tokio::time::timeout(
            Duration::from_secs(3600),
            db_restarted(probe, Duration::from_secs(60), Some(7)),
        )
        .await;
        assert_eq!(waited, Ok(9), "7 was known, 9 is a restart");
    }

    /// #35: a bookkeeping statement stranded on a vanished server must not
    /// hang the worker's loop — it fails after its bound, the loop logs it and
    /// goes on to its next poll.
    #[tokio::test(start_paused = true)]
    async fn a_stranded_bookkeeping_statement_fails_after_its_bound() {
        let t0 = tokio::time::Instant::now();
        let out = bookkeeping(std::future::pending::<Result<(), String>>()).await;
        assert_eq!(t0.elapsed(), Duration::from_secs(SCHEDULE_BOOKKEEPING_TIMEOUT_SECS));
        let err = out.expect_err("a statement that never answers is a failure");
        assert!(err.contains("did not answer"), "{err}");
        assert_eq!(bookkeeping(async { Ok::<_, String>(5) }).await, Ok(5));
        assert_eq!(
            bookkeeping(async { Err::<(), _>("refused".to_string()) }).await,
            Err("refused".into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unchanged_start_time_never_signals() {
        let (_, probe) = probes(vec![Ok(7); 100]);
        let waited = tokio::time::timeout(
            Duration::from_secs(3600),
            db_restarted(probe, Duration::from_secs(60), None),
        )
        .await;
        assert!(waited.is_err(), "no restart, no signal");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pass_inside_its_limit_is_not_reported() {
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = called.clone();
        let out = watch_pass(
            async { 7 },
            Duration::from_secs(100),
            move |_| async move { flag.store(true, std::sync::atomic::Ordering::SeqCst) },
            std::future::pending::<()>(),
        )
        .await;
        assert_eq!(out, Ok(7));
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// Is this tick ready RIGHT NOW? `biased` polls the tick first and falls
    /// through to an already-ready future when it is pending, so readiness is
    /// observable without waiting real time and without pulling in `futures`.
    macro_rules! ready_now {
        ($t:expr) => {
            tokio::select! {
                biased;
                _ = $t.tick() => true,
                _ = std::future::ready(()) => false,
            }
        };
    }
    #[tokio::test(start_paused = true)]
    async fn a_ticker_fires_at_boot() {
        // Every caller wants this now; deferring a first RUN is a schedule
        // concern (PgStore::defer_schedule_start), not a poll one.
        let mut t = ticker(60);
        assert!(ready_now!(t), "the first tick must fire immediately");
    }

    #[tokio::test(start_paused = true)]
    async fn a_missed_tick_does_not_burst() {
        // A laptop asleep for an hour must not wake to sixty queued ticks.
        let mut t = ticker(60);
        assert!(ready_now!(t), "boot tick");
        tokio::time::advance(Duration::from_secs(600)).await; // ten intervals missed
        assert!(ready_now!(t), "one catch-up tick is expected");
        assert!(!ready_now!(t), "but only one — MissedTickBehavior::Delay suppresses the burst");
    }

    #[tokio::test(start_paused = true)]
    async fn the_poll_clock_is_rebuilt_only_when_the_cadence_changes() {
        // Hourly and daily clamp to the same 60s poll, so a clock rebuilt on
        // every read would fire immediately every time — a spin that re-reads
        // the schedule as fast as the database can answer it.
        let mut p = Poll::new(poll_secs(3600));
        assert!(ready_now!(p), "boot tick");
        assert!(!p.follow(86_400), "a cadence with the same poll must not rebuild the clock");
        assert!(!ready_now!(p), "so it keeps counting down instead of firing again");

        // The edit that used to need a restart: hourly → 15s.
        assert!(p.follow(15), "a shorter cadence rebuilds it");
        assert!(ready_now!(p), "a rebuilt clock fires at once");
        tokio::time::advance(Duration::from_secs(15)).await;
        assert!(ready_now!(p), "and then on the NEW cadence, not the boot-time minute");
    }

    /// A cadence the user SHORTENS must speed the loop up, with no restart.
    ///
    /// The endpoint answers 200 and `GET /api/tasks/scheduled` then reports the
    /// new interval, so a loop still waking on its boot-time poll would be
    /// running on a cadence nothing in the system admits to.
    ///
    /// Real seconds, not the paused clock: `should_run` reads the wall clock
    /// through `chrono`, which tokio's time control does not move, so a paused
    /// runtime would leave the poll and the due-check disagreeing. Seconds are
    /// the finest cadence the table stores, hence a test that takes a few.
    #[tokio::test]
    async fn a_shortened_cadence_takes_effect_without_a_restart() {
        use sensei_store::pg_store::SchedulePatch;

        let pg = std::sync::Arc::new(PgStore::connect_test().await.unwrap());
        // `run_scheduled` names its worker with a `&'static str` because every
        // real one is a literal. A throwaway row needs a unique name, so this
        // one is leaked on purpose — a few bytes, once, in a test binary.
        let name: &'static str =
            Box::leak(sensei_store::pg_store::test_support::test_schedule_name().into_boxed_str());
        sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 3)")
            .bind(name)
            .execute(pg.pool())
            .await
            .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let worker = tokio::spawn(run_scheduled(
            pg.clone(),
            name,
            std::sync::Arc::new(crate::notifications::NoopNotifier),
            move || {
                let tx = tx.clone();
                async move {
                    let _ = tx.send(());
                    Ok(())
                }
            },
        ));
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the boot pass runs at once")
            .expect("the loop is alive");

        pg.update_schedule(name, &SchedulePatch { interval_secs: Some(1), ..Default::default() })
            .await
            .unwrap()
            .expect("the row exists");

        // Three more passes fit in seven seconds only if the loop adopted the
        // 1s cadence. Pinned to the boot poll they land at t=3/6/9 and the third
        // never arrives.
        let three_more = async {
            for _ in 0..3 {
                rx.recv().await.expect("the loop is alive");
            }
        };
        let sped_up = tokio::time::timeout(Duration::from_secs(7), three_more).await.is_ok();

        worker.abort();
        sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
            .bind(name)
            .execute(pg.pool())
            .await
            .ok();
        assert!(sped_up, "a cadence patched to 1s must not keep waking on the boot-time 3s poll");
    }

    #[test]
    fn schedule_note_names_the_worker_and_the_reason() {
        let (level, title, body) = super::schedule_failure_note("metrics", "all personas failed");
        assert_eq!(level, crate::notifications::NotifyLevel::Warn);
        assert!(title.contains("metrics"), "title names the worker: {title}");
        assert!(body.contains("all personas failed"), "body names the reason: {body}");
        assert!(
            body.contains("Operations") || body.contains("operations"),
            "the body says where to look: {body}"
        );
    }

    /// A failing pass notifies through the loop's notifier — the wiring the
    /// unit pin above cannot prove. A throwaway worker whose tick always
    /// fails, aborted after the first notification lands.
    #[tokio::test]
    async fn a_failing_pass_notifies_once_per_failure() {
        let pg = std::sync::Arc::new(PgStore::connect_test().await.unwrap());
        let name: &'static str =
            Box::leak(sensei_store::pg_store::test_support::test_schedule_name().into_boxed_str());
        sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
            .bind(name)
            .execute(pg.pool())
            .await
            .unwrap();

        let rec = crate::notifications::test_support::recorder();
        let worker =
            tokio::spawn(super::run_scheduled(pg.clone(), name, rec.clone(), move || async move {
                Err("pass exploded".to_string())
            }));
        let landed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if !rec.notes().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        worker.abort();
        sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
            .bind(name)
            .execute(pg.pool())
            .await
            .ok();
        landed.expect("the boot pass fails and notifies");
        let notes = rec.notes();
        assert_eq!(notes.len(), 1, "one failing pass, one notification");
        assert!(notes[0].2.contains("pass exploded"), "the reason rides along: {}", notes[0].2);
    }
}
