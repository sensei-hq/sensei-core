use super::*;

// ── activity.task_failures — the restart list ─────────────────────

// ── Task executions — boot reconcile (D6b) ────────────────────────

// ── Schedules · the code↔table agreement ────────────────────────────────────
//
// `sensei.schedules` is user-editable, and `model::task::schedule::SCHEDULABLE` is the
// code-side list of workers that actually exist. They must agree in BOTH
// directions, and this is the test `api/handlers/scheduled_tasks.rs` asks for in
// its own comment — "Registry, not reflection — keep in step when a worker is
// added" — turned from a hope into a build failure.
//
// Mirrors the existing TaskKind::ALL ↔ sensei.task_execution_kind test.

#[tokio::test]
async fn every_schedulable_worker_has_a_schedule_row() {
    // A worker with no row never runs, and nothing would say so.
    let s = pg_store().await;
    let rows: Vec<(String,)> =
        query_as("SELECT name FROM sensei.schedules").fetch_all(s.pool()).await.unwrap();
    let seeded: Vec<String> = rows.into_iter().map(|(n,)| n).collect();
    for name in sensei_model::model::task::schedule::SCHEDULABLE {
        assert!(
            seeded.iter().any(|n| n == name),
            "{name} is schedulable in code but has no sensei.schedules row — it would \
             never run. Add it to database/import/staging/schedules.jsonl."
        );
    }
}

#[tokio::test]
async fn every_schedule_row_names_a_real_worker() {
    // A row naming no worker is a typo that silently does nothing.
    let s = pg_store().await;
    // The scan is table-wide, so it also sees the throwaway rows of any test
    // running beside it. Those are skipped by prefix — and a worker may not take
    // the prefix, or the skip would hide the very drift this test exists for.
    for name in sensei_model::model::task::schedule::SCHEDULABLE {
        assert!(
            !name.starts_with(crate::pg_store::test_support::TEST_SCHEDULE_PREFIX),
            "{name} may not start with the test-row prefix — the scan below would skip it"
        );
    }
    let rows: Vec<(String,)> =
        query_as("SELECT name FROM sensei.schedules").fetch_all(s.pool()).await.unwrap();
    for (name,) in rows {
        if name.starts_with(crate::pg_store::test_support::TEST_SCHEDULE_PREFIX) {
            continue;
        }
        assert!(
            sensei_model::model::task::schedule::SCHEDULABLE.contains(&name.as_str()),
            "sensei.schedules has a row for {name:?}, but no such worker exists in \
             model::task::schedule::SCHEDULABLE — either add the worker or remove the row."
        );
    }
}

#[tokio::test]
async fn a_zero_interval_is_rejected_by_the_database() {
    // Not by a runtime fallback: a zero interval busy-loops a core, so it must be
    // unrepresentable rather than quietly corrected.
    let s = pg_store().await;
    let err = sqlx_core::query::query(
        "INSERT INTO sensei.schedules(name, interval_secs) VALUES('_test:zero', 0)",
    )
    .execute(s.pool())
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("interval_secs"),
        "a zero interval must violate the CHECK, got: {err}"
    );
}

#[tokio::test]
async fn a_day_outside_monday_to_sunday_is_rejected() {
    // ISO 1..7. An 8 would match no weekday and the task would silently never run.
    let s = pg_store().await;
    let err = sqlx_core::query::query(
        "INSERT INTO sensei.schedules(name, interval_secs, days) \
         VALUES('_test:day8', 60, ARRAY[8]::smallint[])",
    )
    .execute(s.pool())
    .await
    .unwrap_err();
    assert!(err.to_string().contains("days"), "day 8 must violate the CHECK, got: {err}");
}

// ── Schedules · load + record a run ─────────────────────────────────────────

#[tokio::test]
async fn load_schedule_reads_the_row_a_worker_runs_on() {
    let s = pg_store().await;
    // `metrics` is seeded, so this is the real path a worker takes on boot.
    let sched = s.load_schedule("metrics").await.unwrap().expect("metrics is seeded");
    assert_eq!(sched.name, "metrics");
    assert!(sched.enabled);
    assert!(sched.interval_secs > 0, "the CHECK guarantees this; the loader must not zero it");
}

#[tokio::test]
async fn load_schedule_is_none_for_an_unknown_worker() {
    // None, not a fabricated default: a worker with no row must be visibly
    // unscheduled rather than silently running on an invented cadence.
    let s = pg_store().await;
    assert!(s.load_schedule("_test:no-such-worker").await.unwrap().is_none());
}

#[tokio::test]
async fn marking_a_run_records_the_outcome_and_clears_a_stale_error() {
    let s = pg_store().await;
    let name = test_schedule_name();
    sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
        .bind(&name)
        .execute(s.pool())
        .await
        .unwrap();

    // A failure is recorded with its reason.
    s.mark_schedule_run(&name, Err("boom".into()), 10).await.unwrap();
    let after_fail = s.load_schedule(&name).await.unwrap().unwrap();
    assert_eq!(after_fail.last_ok, Some(false));
    assert_eq!(after_fail.last_error.as_deref(), Some("boom"));
    assert!(after_fail.last_run_at.is_some(), "an attempt is a run, even a failed one");

    // A later success CLEARS it — a stale error sitting beside a healthy run
    // reads as "still broken" to anyone scanning the table.
    s.mark_schedule_run(&name, Ok(()), 10).await.unwrap();
    let after_ok = s.load_schedule(&name).await.unwrap().unwrap();
    assert_eq!(after_ok.last_ok, Some(true));
    assert_eq!(after_ok.last_error, None, "success must clear the previous error");

    sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
        .bind(&name)
        .execute(s.pool())
        .await
        .ok();
}

/// A skipped tick records WHY it skipped: "disabled" and "outside its
/// window" are different answers to "why has this not run", and the UI
/// reads them from the row.
#[tokio::test]
async fn marking_a_skip_records_the_reason_and_when() {
    let s = pg_store().await;
    let name = test_schedule_name();
    sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
        .bind(&name)
        .execute(s.pool())
        .await
        .unwrap();
    assert_eq!(s.load_schedule(&name).await.unwrap().unwrap().last_skip_reason, None);

    s.mark_schedule_skip(&name, "outside_window").await.unwrap();
    let after = s.load_schedule(&name).await.unwrap().unwrap();
    assert_eq!(after.last_skip_reason.as_deref(), Some("outside_window"));
    assert!(after.last_skip_at.is_some());

    sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
        .bind(&name)
        .execute(s.pool())
        .await
        .ok();
}

/// #96: how long a scheduled pass takes, on average. `None` until a pass has
/// been timed — runs from before durations were recorded are not invented.
#[tokio::test]
async fn a_schedule_averages_the_duration_of_its_timed_runs() {
    let s = pg_store().await;
    let name = test_schedule_name();
    sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
        .bind(&name)
        .execute(s.pool())
        .await
        .unwrap();
    assert_eq!(s.load_schedule(&name).await.unwrap().unwrap().avg_ms, None, "nothing timed yet");

    s.mark_schedule_run(&name, Ok(()), 100).await.unwrap();
    s.mark_schedule_run(&name, Err("slow".into()), 300).await.unwrap();
    assert_eq!(s.load_schedule(&name).await.unwrap().unwrap().avg_ms, Some(200));

    sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
        .bind(&name)
        .execute(s.pool())
        .await
        .ok();
}

/// #283: a pass in progress is visible — `running_since` is set when it starts
/// and cleared when it ends — and an overrun is a recorded failure that does not
/// pretend the pass completed (`last_run_at` is untouched until it does).
#[tokio::test]
async fn a_pass_in_progress_and_its_overrun_are_recorded() {
    let s = pg_store().await;
    let name = test_schedule_name();
    sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
        .bind(&name)
        .execute(s.pool())
        .await
        .unwrap();

    s.mark_schedule_started(&name).await.unwrap();
    let running = s.load_schedule(&name).await.unwrap().unwrap();
    assert!(running.running_since.is_some(), "a started pass is visible");

    s.mark_schedule_overrun(&name, "still running after 1800s").await.unwrap();
    let over = s.load_schedule(&name).await.unwrap().unwrap();
    assert_eq!(over.last_ok, Some(false));
    assert_eq!(over.last_error.as_deref(), Some("still running after 1800s"));
    assert!(over.running_since.is_some(), "an overrun pass is still running");
    assert_eq!(over.last_run_at, None, "an overrun is not a completed pass");

    s.mark_schedule_run(&name, Ok(()), 5).await.unwrap();
    let done = s.load_schedule(&name).await.unwrap().unwrap();
    assert_eq!(done.running_since, None, "finishing clears it");
    assert_eq!(done.last_ok, Some(true), "the pass's own outcome replaces the overrun");

    s.mark_schedule_started(&name).await.unwrap();
    s.clear_schedule_running(&name).await.unwrap();
    assert_eq!(
        s.load_schedule(&name).await.unwrap().unwrap().running_since,
        None,
        "a boot clears a pass the last daemon left"
    );

    sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
        .bind(&name)
        .execute(s.pool())
        .await
        .ok();
}

// ── Schedules · reading them all, and editing one ───────────────────────────

/// `(interval_secs, modified_at)` for a schedule, straight from SQL — the two
/// values the seed guard compares. `table` selects the live row or the staged
/// datafile row, so a test can assert against what the deploy will actually
/// bring rather than against a hard-coded copy of the datafile.
async fn schedule_state(
    s: &PgStore,
    table: &str,
    name: &str,
) -> (i32, chrono::DateTime<chrono::Utc>) {
    query_as(&format!("SELECT interval_secs, modified_at FROM {table} WHERE name = $1"))
        .bind(name)
        .fetch_one(s.pool())
        .await
        .unwrap()
}

/// Force a schedule's `(interval_secs, modified_at)` — the two halves of the
/// seed guard — without going through the patch path that bumps the timestamp.
async fn set_schedule_row(s: &PgStore, name: &str, state: (i32, chrono::DateTime<chrono::Utc>)) {
    sqlx_core::query::query(
        "UPDATE sensei.schedules SET interval_secs = $2, modified_at = $3 WHERE name = $1",
    )
    .bind(name)
    .bind(state.0)
    .bind(state.1)
    .execute(s.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn list_schedules_returns_every_worker_with_its_state() {
    // The read behind GET /api/tasks/scheduled. It must return the TABLE, not a
    // code-side list — that static registry is what this slice retires.
    let s = pg_store().await;
    // Two probes, inserted in REVERSE name order. Without them the ordering
    // claim below only bites while this heap happens to be out of order: a
    // freshly deployed table is written in the datafile's own alphabetical
    // order, so an unsorted seq scan would return exactly the sorted list and
    // the assertion would pass against a query that had lost its ORDER BY. They
    // share a stem, so their relative order is the same under every collation.
    let stem = test_schedule_name();
    let (early, late) = (format!("{stem}:a"), format!("{stem}:b"));
    for name in [&late, &early] {
        sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
            .bind(name)
            .execute(s.pool())
            .await
            .unwrap();
    }

    let all = s.list_schedules().await.unwrap();
    for name in sensei_model::model::task::schedule::SCHEDULABLE {
        let row = all
            .iter()
            .find(|r| r.name == *name)
            .unwrap_or_else(|| panic!("{name} is schedulable but missing from list_schedules"));
        assert!(row.interval_secs > 0, "{name} must carry the cadence the CHECK guarantees");
    }
    let names: Vec<&str> = all.iter().map(|r| r.name.as_str()).collect();
    let pos = |n: &str| names.iter().position(|x| *x == n).unwrap_or_else(|| panic!("{n} missing"));
    assert!(
        pos(&early) < pos(&late),
        "the row written LAST but sorting first must come back first"
    );
    // Workers only for the whole-list claim: a throwaway row belongs to whatever
    // test is running beside this one, and the database's collation need not
    // agree with Rust's byte order on a punctuated name.
    let workers: Vec<&str> =
        names.iter().copied().filter(|n| !n.starts_with(TEST_SCHEDULE_PREFIX)).collect();
    let sorted = {
        let mut n = workers.clone();
        n.sort_unstable();
        n
    };
    assert_eq!(workers, sorted, "rows come back in name order so the UI needs no sort");

    for name in [&early, &late] {
        sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
            .bind(name)
            .execute(s.pool())
            .await
            .ok();
    }
}

#[tokio::test]
async fn update_schedule_writes_only_the_fields_it_was_given() {
    // PATCH semantics: an absent field is "leave alone", not "clear".
    let s = pg_store().await;
    let name = test_schedule_name();
    sqlx_core::query::query(
        "INSERT INTO sensei.schedules(name, interval_secs, days) \
         VALUES($1, 60, ARRAY[1,2]::smallint[])",
    )
    .bind(&name)
    .execute(s.pool())
    .await
    .unwrap();

    let patch = SchedulePatch { interval_secs: Some(900), ..Default::default() };
    let after = s.update_schedule(&name, &patch).await.unwrap().expect("the row exists");
    assert_eq!(after.interval_secs, 900);
    assert!(after.enabled, "enabled was not in the patch, so it must be untouched");
    assert_eq!(after.days, vec![1, 2], "days were not in the patch either");

    // A window set as a PAIR, then cleared back to "any time".
    let hm = |h, m| chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap();
    let window = (hm(22, 0), hm(5, 0));
    let patch = SchedulePatch { window: Some(Some(window)), ..Default::default() };
    let after = s.update_schedule(&name, &patch).await.unwrap().unwrap();
    assert_eq!((after.window_start.unwrap(), after.window_end.unwrap()), window);
    assert_eq!(after.interval_secs, 900, "the earlier edit survives the next patch");

    let patch = SchedulePatch { window: Some(None), days: Some(None), ..Default::default() };
    let after = s.update_schedule(&name, &patch).await.unwrap().unwrap();
    assert_eq!(after.window_start, None, "an explicit clear means any time");
    assert_eq!(after.window_end, None);
    assert!(after.days.is_empty(), "and every day");

    sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
        .bind(&name)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn update_schedule_is_none_for_a_worker_with_no_row() {
    // None, not a fabricated insert: the legal names are code-side, and a row
    // conjured by a PATCH would name a worker nobody validated.
    let s = pg_store().await;
    let patch = SchedulePatch { enabled: Some(false), ..Default::default() };
    assert!(s.update_schedule("_test:no-such-worker", &patch).await.unwrap().is_none());
}

#[tokio::test]
async fn update_schedule_does_not_disturb_the_runtime_state() {
    // last_run_at / last_ok / last_error belong to the daemon. Editing a cadence
    // must not read as "it just ran", nor erase a recorded failure.
    let s = pg_store().await;
    let name = test_schedule_name();
    sqlx_core::query::query("INSERT INTO sensei.schedules(name, interval_secs) VALUES($1, 60)")
        .bind(&name)
        .execute(s.pool())
        .await
        .unwrap();
    s.mark_schedule_run(&name, Err("boom".into()), 10).await.unwrap();
    let before = s.load_schedule(&name).await.unwrap().unwrap();

    let patch = SchedulePatch { enabled: Some(false), ..Default::default() };
    let after = s.update_schedule(&name, &patch).await.unwrap().unwrap();
    assert!(!after.enabled);
    assert_eq!(after.last_run_at, before.last_run_at);
    assert_eq!(after.last_ok, Some(false));
    assert_eq!(after.last_error.as_deref(), Some("boom"));

    sqlx_core::query::query("DELETE FROM sensei.schedules WHERE name = $1")
        .bind(&name)
        .execute(s.pool())
        .await
        .ok();
}

#[tokio::test]
async fn a_user_edit_survives_the_seed_import() {
    // THE behaviour of this endpoint. Deploy order is apply → import, so the seed
    // otherwise has the last word: an edit that does not bump `modified_at` is
    // silently reverted by the next `dbd deploy` and the user never learns why.
    // Asserted through the REAL procedure, because the guard lives in SQL.
    let s = pg_store().await;
    // The datafile's own claim, read from staging rather than hard-coded, so this
    // still tests the guard after someone edits schedules.jsonl.
    let seed = schedule_state(&s, "staging.schedules", "contribute").await;
    // Start from the state a fresh deploy leaves: an earlier run's leftover edit
    // would otherwise make the control below pass for the wrong reason.
    crate::pg_store::test_support::restore_seeded_schedule(&s, "contribute").await;

    let patch = SchedulePatch { interval_secs: Some(4242), ..Default::default() };
    s.update_schedule("contribute", &patch).await.unwrap().expect("contribute is seeded");
    let (_, edited_modified) = schedule_state(&s, "sensei.schedules", "contribute").await;
    assert!(
        edited_modified > seed.1,
        "the edit must bump modified_at past the datafile's — that is the whole guard"
    );

    s.execute_raw("CALL staging.import_schedules()").await.unwrap();
    assert_eq!(
        schedule_state(&s, "sensei.schedules", "contribute").await.0,
        4242,
        "the seed must not revert a user's cadence"
    );

    // The control: a row OLDER than the datafile is overwritten, which is what
    // an un-bumped edit would have been. Without it the assertion above would
    // also pass against an import that quietly does nothing. It restores the row
    // too — the import writes the seed's own values back.
    set_schedule_row(&s, "contribute", (4242, seed.1 - chrono::Duration::days(1))).await;
    s.execute_raw("CALL staging.import_schedules()").await.unwrap();
    assert_eq!(
        schedule_state(&s, "sensei.schedules", "contribute").await,
        seed,
        "a stale row is exactly what the datafile is allowed to overwrite"
    );
}

#[tokio::test]
async fn signing_out_stops_the_persona_being_enumerated_for_sync() {
    // Sign-out took no `State` and touched no database, so `session_slot` and
    // `verified_at` both survived it. `signed_in_personas` keys on exactly those
    // two columns, so the cycle kept listing a persona whose Keychain slot had
    // just been emptied: every 60s `live_access_token` returned SignedOut, and on
    // a single-persona install `failures.len() == total` made `tick` return Err.
    // A deliberate, clean sign-out red-lighted `schedules.dojo_sync` FOREVER,
    // surfaced in the app as "failing".
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let slot = format!("ztest-signout-{uniq}");
    let id = s.upsert_persona(&slot, true).await.unwrap();
    sqlx_core::query::query(
        "UPDATE sensei.personas SET verified_at = now(), session_slot = $2, \
                                    github_login = 'ztest-login' WHERE id = $1",
    )
    .bind(id)
    .bind(&slot)
    .execute(s.pool())
    .await
    .unwrap();
    assert!(
        s.signed_in_personas().await.unwrap().contains(&slot),
        "precondition: a signed-in persona is enumerated"
    );

    let cleared = s.clear_persona_session(&slot).await.unwrap();

    let listed = s.signed_in_personas().await.unwrap();
    let after: (Option<String>, Option<String>, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx_core::query_as::query_as(
            "SELECT session_slot, github_login, verified_at FROM sensei.personas WHERE id = $1",
        )
        .bind(id)
        .fetch_one(s.pool())
        .await
        .unwrap();
    sqlx_core::query::query("DELETE FROM sensei.personas WHERE id = $1")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();

    assert!(cleared, "the row was found and cleared");
    assert!(!listed.contains(&slot), "a signed-out persona must not be swept up by the cycle");
    assert_eq!(after.0, None, "the Keychain slot no longer names anything");
    // The VERIFIED IDENTITY is not destroyed. Which GitHub account this persona
    // is remains true after a sign-out, and re-deriving it would mean a second
    // OAuth round trip to learn something already proved. Both columns are
    // asserted: a mutation probe that nulled `verified_at` passed while only
    // `github_login` was checked, so half the claim was unguarded.
    assert_eq!(after.1.as_deref(), Some("ztest-login"), "signing out is not un-verifying");
    assert!(after.2.is_some(), "the proof of verification survives a sign-out too");
}

#[tokio::test]
async fn signing_out_a_slot_nobody_holds_is_reported_as_such() {
    // The daemon must be able to tell "I forgot your session" from "there was
    // nothing to forget" — a sign-out that reports success for an unknown slot
    // would hide a persona/slot mismatch, which is exactly the class of bug the
    // `session_slot` column was added to fix.
    let s = pg_store().await;
    let missing = format!("ztest-absent-{}", uuid::Uuid::new_v4());
    assert!(!s.clear_persona_session(&missing).await.unwrap());
}

#[tokio::test]
async fn signing_out_matches_the_slot_however_the_caller_cased_the_persona() {
    // The persona reaches `POST /api/auth/signout` from a QUERY STRING, and the
    // two halves of sign-out disagreed about case. The Keychain half lowercases
    // (`account_for`, with a test saying "Sensei-HQ" and "sensei-hq" must not
    // become two half-signed-in states); `link_persona_identity` also stores
    // `session_slot` lowercased. But the registry half compared the RAW
    // parameter, so `?persona=Sensei-HQ` deleted the credentials and matched no
    // row — leaving `session_slot` set.
    //
    // That is the precise failure the sign-out fix exists to prevent, restored
    // by a capital letter: `signed_in_personas` keys on that column, so the cycle
    // keeps selecting a persona whose Keychain slot is now empty, resolves
    // SignedOut every 60s, and on a single-persona install pins
    // `schedules.dojo_sync.last_ok = false` forever. And it is silent —
    // `clear_persona_session` returns `Ok(false)`, not an error, so the handler
    // reports `ok: true` over a sign-out that half happened.
    let s = pg_store().await;
    let uniq = uuid::Uuid::new_v4();
    let gh_id: i64 = (uniq.as_u128() % 1_000_000) as i64 + 700_000;
    // Mixed case throughout, exactly as it would arrive on the query string.
    let hint = format!("Ztest-SignOut-{uniq}");

    s.upsert_persona(&hint, true).await.unwrap();
    let id = s
        .link_persona_identity(&crate::pg_store::PersonaIdentityRow {
            persona_hint: &hint,
            github_login: "ztest-cased-login",
            github_user_id: gh_id,
            primary_email: None,
            verified_emails: &[],
        })
        .await
        .unwrap();

    let slot: Option<String> =
        query_as::<_, (Option<String>,)>("SELECT session_slot FROM sensei.personas WHERE id = $1")
            .bind(id)
            .fetch_one(s.pool())
            .await
            .unwrap()
            .0;
    // Not an assumption about the writer — read back, so this test fails loudly
    // if `link_persona_identity` ever stops normalising and the mismatch moves.
    assert_eq!(
        slot.as_deref(),
        Some(hint.to_lowercase().as_str()),
        "precondition: the sign-in stores the slot lowercased"
    );
    assert!(
        s.signed_in_personas().await.unwrap().contains(&hint.to_lowercase()),
        "precondition: the persona is enumerated for sync"
    );

    // What the handler passes: the query parameter, uncased.
    let cleared = s.clear_persona_session(&hint).await.unwrap();

    let listed = s.signed_in_personas().await.unwrap();
    sqlx_core::query::query("DELETE FROM sensei.personas WHERE id = $1")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();

    assert!(cleared, "signing out must find the row the sign-in wrote, whatever the caller's case");
    assert!(
        !listed.contains(&hint.to_lowercase()),
        "and the cycle must stop enumerating a persona whose credentials are gone"
    );
}

// ── watchdog abandonment — the health count (#188) ────────────────

// ── activity.wave_runs — wave history ────────────────────────────────

// One test, sequential: abandonment sweeps every open row, so a split-out
// abandon test could steal the open-close test's row mid-flight.
#[tokio::test]
async fn wave_runs_open_close_list_and_boot_abandon() {
    let s = pg_store().await;
    let key = format!("wave-test-{}", uuid::Uuid::new_v4());
    let id = s.open_wave_run("transcript", &key, Some(4242), 4).await.unwrap();
    assert!(!id.is_nil());
    let close = crate::pg_store::WaveRunClose {
        wave: "transcript",
        key: &key,
        settled: 3,
        total: 4,
        outcome: "done",
    };
    let closed = s.close_wave_run(&close).await.unwrap();
    assert!(closed, "the open row closes");
    let closed_again = s.close_wave_run(&close).await.unwrap();
    assert!(!closed_again, "no second open row to close");
    let rows = s.list_wave_runs(Some("transcript"), 10).await.unwrap();
    let row = rows.iter().find(|r| r["key"] == key).expect("the wave lists");
    assert_eq!(row["settled"], 3);
    assert_eq!(row["outcome"], "done");
    assert_eq!(row["parent_task_id"], 4242);
    // History rows carry their identity: (wave, key) recurs across sessions
    // (keys restart per boot), so the UI keys rendered rows by id.
    assert_eq!(row["id"].as_str().unwrap(), id.to_string());

    // A row opened before this boot that never closed died with its session.
    let stale = format!("wave-abandon-{}", uuid::Uuid::new_v4());
    s.open_wave_run("sync", &stale, None, 2).await.unwrap();
    let n = s.abandon_open_wave_runs(chrono::Utc::now()).await.unwrap();
    assert!(n >= 1);
    let rows = s.list_wave_runs(Some("sync"), 10).await.unwrap();
    let row = rows.iter().find(|r| r["key"] == stale).expect("the wave lists");
    assert_eq!(row["outcome"], "abandoned");
}

// ── orphan re-queue sweep ─────────────────────────────────────────────

#[tokio::test]
async fn orphaned_task_rows_lists_only_unparented_orphans_below_max() {
    let s = pg_store().await;
    let tag = uuid::Uuid::new_v4().to_string();
    let seed = |task_id: i64, parent: Option<i64>, kind: &str, retry: i32, error: &str| {
        let fp = format!("/_test/orphan/{tag}");
        let kind = kind.to_string();
        let error = error.to_string();
        let s = &s;
        async move {
            let id = s
                .start_task_execution(&crate::pg_store::TaskExecutionStart {
                    task_id,
                    parent_task_id: parent,
                    task_kind: &kind,
                    folder_path: &fp,
                    path: "src/x.rs",
                    retry_number: retry,
                    retried_from: None,
                })
                .await
                .unwrap();
            s.fail_task_execution(&id, 5, &error).await.unwrap();
        }
    };
    // Taken: crash orphan, unparented, under MAX.
    seed(310001, None, "process_file", 0, "orphaned: daemon restarted while task was running")
        .await;
    // Left: parented (wave/folder children re-drive covers), legit failure,
    // exhausted, tested in the sweep, not here — the query filters orphans only.
    seed(310002, Some(99), "process_file", 0, "orphaned: daemon restarted while task was running")
        .await;
    seed(310003, None, "process_file", 0, "parse blew up").await;
    let rows =
        s.orphaned_task_rows(3, chrono::Utc::now() - chrono::Duration::hours(1)).await.unwrap();
    let ours: Vec<_> =
        rows.into_iter().filter(|r| r["folderPath"] == format!("/_test/orphan/{tag}")).collect();
    assert_eq!(ours.len(), 1, "only the unparented orphan: {ours:?}");
    assert_eq!(ours[0]["taskId"].as_i64(), Some(310001));
}

// ── retried_from_execution_id — retry lineage ─────────────────────────

// ── activity.alert_acks — ack dispositions ────────────────────────────

#[tokio::test]
async fn alert_acks_round_trip_and_clear_bumps_seen_clears() {
    let s = pg_store().await;
    let key = format!("ack-test-{}", uuid::Uuid::new_v4());
    // Fresh: no row.
    let rows = s.list_alert_acks().await.unwrap();
    assert!(!rows.iter().any(|r| r["key"] == key));
    // Ack writes through.
    let row = s.set_alert_ack("task", &key, true).await.unwrap();
    assert_eq!(row["acked"], true);
    assert_eq!(row["seen_clears"], 0);
    let rows = s.list_alert_acks().await.unwrap();
    assert!(rows.iter().any(|r| r["key"] == key && r["acked"] == true));
    // A client-observed clear un-acks AND records the clear (recurrence
    // memory) — it must not delete the row outright.
    let row = s.set_alert_ack("task", &key, false).await.unwrap();
    assert_eq!(row["acked"], false);
    assert_eq!(row["seen_clears"], 1);
    // Cleanup: this table has no TTL for acked rows.
    sqlx_core::query::query("DELETE FROM activity.alert_acks WHERE alert_key = $1")
        .bind(&key)
        .execute(s.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn alert_ack_write_prunes_stale_cleared_rows() {
    let s = pg_store().await;
    let stale = format!("ack-stale-{}", uuid::Uuid::new_v4());
    let fresh = format!("ack-fresh-{}", uuid::Uuid::new_v4());
    sqlx_core::query::query(
        "INSERT INTO activity.alert_acks(class, alert_key, acked, seen_clears, updated_at) VALUES
         ('task', $1, false, 2, now() - interval '100 days'),
         ('task', $2, false, 1, now())",
    )
    .bind(&stale)
    .bind(&fresh)
    .execute(s.pool())
    .await
    .unwrap();
    // Any write prunes cleared rows untouched for 90+ days.
    s.set_alert_ack("task", &format!("ack-trigger-{}", uuid::Uuid::new_v4()), true).await.unwrap();
    let rows = s.list_alert_acks().await.unwrap();
    assert!(!rows.iter().any(|r| r["key"] == stale), "stale cleared row pruned");
    assert!(rows.iter().any(|r| r["key"] == fresh), "fresh cleared row kept");
    sqlx_core::query::query(
        "DELETE FROM activity.alert_acks WHERE alert_key = $1 OR alert_key LIKE 'ack-trigger-%'",
    )
    .bind(&fresh)
    .execute(s.pool())
    .await
    .unwrap();
}

// ── phase timing ──────────────────────────────────────────────────────

#[tokio::test]
async fn complete_task_execution_persists_phase_splits() {
    let s = pg_store().await;
    let fp = format!("/_test/phases/{}", uuid::Uuid::new_v4());
    let id = s
        .start_task_execution(&crate::pg_store::TaskExecutionStart {
            task_id: 91001,
            parent_task_id: None,
            task_kind: "process_file",
            folder_path: &fp,
            path: "src/x.rs",
            retry_number: 0,
            retried_from: None,
        })
        .await
        .unwrap();
    let phases = serde_json::json!({"parse_ms": 12, "compile_wait_ms": 34});
    s.complete_task_execution(&id, 7, 50, Some(&phases)).await.unwrap();
    let got: (Option<serde_json::Value>,) = sqlx_core::query_as::query_as(
        "SELECT phases_ms FROM activity.task_executions WHERE id = $1",
    )
    .bind(id)
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(got.0.as_ref().and_then(|v| v.get("parse_ms")), Some(&serde_json::json!(12)));
    assert_eq!(got.0.as_ref().and_then(|v| v.get("compile_wait_ms")), Some(&serde_json::json!(34)));
    assert!(
        got.0.as_ref().and_then(|v| v.get("resolve_ms")).is_none(),
        "absent phases read missing"
    );
}
