//! One database per test (#183): isolation by construction.
//!
//! Every DB test used to share `sensei_test`, so a database-wide operation in
//! one test — a heal, a prune, a rescan sweep — destroyed a sibling's fixture
//! mid-flight, and the failure surfaced in an unrelated module. Fifteen test
//! gates — blocking mutexes held across a test's whole span — were each added
//! after someone first debugged a confusing failure; they are gone, because
//! a test's database is now its own.
//!
//! Now the first [`PgStore::connect_test`](super::PgStore::connect_test) on a
//! test's thread clones the lane's template (`STRATEGY FILE_COPY`, ~0.2s)
//! into a database of its own, and every later connect on that thread reuses
//! it. Libtest runs each test on its own thread, so a thread is a test. The
//! clone is dropped when the thread exits; a crashed run's clones are swept,
//! by age, at the start of the next.
//!
//! The template is per lane — `sensei_test_<lane>`, printed by
//! `scripts/lane-db-url.sh` — so parallel lanes stamp and clone their own
//! instead of fighting over one shared `sensei_test`. It is converged by
//! `make test-template` and written by no test. Set
//! `SENSEI_TEST_SHARED_DB=1` to run against it directly instead — for one
//! test at a time: with no gates left, a whole suite on one database
//! collides again. An explicit `TEST_DATABASE_URL` still wins everywhere.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use sqlx_core::connection::Connection;
use sqlx_core::executor::Executor;
use sqlx_postgres::PgConnection;

/// Every per-test database starts with this, so the sweep can find them.
const PREFIX: &str = "sensei_test_iso_";
/// A clone older than this is a crashed run's, never a live test's.
const STALE_AFTER_SECS: u64 = 2 * 60 * 60;

static SEQ: AtomicU32 = AtomicU32::new(0);
static SWEPT: OnceLock<()> = OnceLock::new();
/// Whether the template matches the DDL tree — checked once per run (#142).
static CURRENT: OnceLock<Result<(), String>> = OnceLock::new();
/// The default base URL when `TEST_DATABASE_URL` is unset — resolved once
/// per run, so a suite of thousands of threads shells out to git exactly once.
static DEFAULT_BASE: OnceLock<String> = OnceLock::new();

thread_local! {
    static OWN: RefCell<Option<Owned>> = const { RefCell::new(None) };
}

/// This thread's clone; dropping it drops the database.
struct Owned {
    name: String,
    admin_url: String,
}

impl Drop for Owned {
    fn drop(&mut self) {
        let sql = format!("DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)", self.name);
        if let Err(e) = on_admin_blocking(&self.admin_url, vec![sql]) {
            eprintln!("test_db: could not drop {}: {e}", self.name);
        }
    }
}

/// The URL a test connects to: its own clone, or the shared database when
/// `SENSEI_TEST_SHARED_DB` is set.
pub(super) async fn url() -> Result<String, String> {
    let base = std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| default_base());
    let template = database_of(&base).ok_or_else(|| format!("no database in {base}"))?;
    let admin_url = with_database(&base, "postgres");
    CURRENT.get_or_init(|| check_template(&admin_url, &template)).clone()?;
    if std::env::var_os("SENSEI_TEST_SHARED_DB").is_some() {
        return Ok(base);
    }
    if let Some(name) = OWN.with(|o| o.borrow().as_ref().map(|o| o.name.clone())) {
        return Ok(with_database(&base, &name));
    }

    SWEPT.get_or_init(|| {
        if let Err(e) = sweep_stale(&admin_url) {
            eprintln!("test_db: stale-clone sweep failed: {e}");
        }
    });

    let name = make_clone(&mut None, &admin_url, &template).await?;
    OWN.with(|o| *o.borrow_mut() = Some(Owned { name: name.clone(), admin_url }));
    Ok(with_database(&base, &name))
}

/// Drop every clone no live run owns — a finished run's unused ready clones,
/// a crashed run's — so a concurrent run's live clones are never touched.
fn sweep_stale(admin_url: &str) -> Result<(), String> {
    let admin_url = admin_url.to_string();
    std::thread::spawn(move || -> Result<(), String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        rt.block_on(async {
            let mut c = PgConnection::connect(&admin_url).await.map_err(|e| e.to_string())?;
            let names: Vec<(String,)> = sqlx_core::query_as::query_as(
                "SELECT datname::text FROM pg_database WHERE datname LIKE 'sensei\\_test\\_iso\\_%'",
            )
            .fetch_all(&mut c)
            .await
            .map_err(|e| e.to_string())?;
            for (name,) in names {
                if is_orphan(&name) {
                    let _ = c.execute(format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)").as_str()).await;
                }
            }
            Ok(())
        })
    })
    .join()
    .map_err(|_| "sweep thread panicked".to_string())?
}

/// One clone of `template`, on a (re)used maintenance connection.
async fn make_clone(
    admin: &mut Option<PgConnection>,
    admin_url: &str,
    template: &str,
) -> Result<String, String> {
    if admin.is_none() {
        *admin = Some(
            PgConnection::connect(admin_url).await.map_err(|e| format!("test_db admin: {e}"))?,
        );
    }
    let conn = admin.as_mut().expect("just connected");
    let name = format!(
        "{PREFIX}{}_{}_{}",
        now_secs(),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let create = format!("CREATE DATABASE \"{name}\" TEMPLATE \"{template}\" STRATEGY FILE_COPY");
    // A template must have no other session; one that is momentarily connected
    // (a migration, a psql) clears in moments, so wait it out — boundedly.
    let mut attempt = 0;
    loop {
        match conn.execute(create.as_str()).await {
            Ok(_) => return Ok(name),
            Err(e) if e.to_string().contains("being accessed by other users") && attempt < 50 => {
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(e) => return Err(format!("test_db: {create}: {e}")),
        }
    }
}

/// Whether no live run owns `name`: its process has exited, or it is older
/// than any test could be.
fn is_orphan(name: &str) -> bool {
    let Some(created) = created_at(name) else { return false };
    let pid = name
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split('_').nth(1))
        .and_then(|p| p.parse::<u32>().ok());
    created < now_secs().saturating_sub(STALE_AFTER_SECS)
        || pid.is_some_and(|p| !sensei_foundation::util::pid_alive(p))
}

/// The template against the DDL tree it must match: the fingerprint
/// `scripts/test-template-fingerprint.sh` prints now, against the one it
/// stamped on the template when it was built. Read from the shared catalog, so
/// nothing connects to the template (a session there would block every clone).
fn check_template(admin_url: &str, template: &str) -> Result<(), String> {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-template-fingerprint.sh");
    let out = std::process::Command::new(&script)
        .output()
        .map_err(|e| format!("test_db: running {}: {e}", script.display()))?;
    if !out.status.success() {
        return Err(format!(
            "test_db: {} failed: {}",
            script.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let current = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let template_name = template;
    let (admin_url, template) = (admin_url.to_string(), template.to_string());
    let stamp = std::thread::spawn(move || -> Result<Option<String>, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async {
            let mut c = PgConnection::connect(&admin_url).await.map_err(|e| e.to_string())?;
            let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
                "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
            )
            .bind(&template)
            .fetch_optional(&mut c)
            .await
            .map_err(|e| e.to_string())?;
            Ok(row.and_then(|(d,)| d))
        })
    })
    .join()
    .map_err(|_| "test_db: template check panicked".to_string())??;
    template_is_current(template_name, stamp.as_deref(), &current)
}

/// The base URL when `TEST_DATABASE_URL` is unset: this checkout's lane
/// template. A checkout that cannot run the lane script falls back to the
/// shared `sensei_test` — today's behavior, unchanged for those flows.
fn default_base() -> String {
    DEFAULT_BASE
        .get_or_init(|| {
            let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts/lane-db-url.sh");
            lane_template_url(&script).unwrap_or_else(|| {
                format!(
                    "postgresql://localhost:{}/sensei_test",
                    sensei_foundation::DEFAULT_POSTGRES_PORT
                )
            })
        })
        .clone()
}

/// The lane's template URL from the lane script — `None` when the script
/// fails or prints nothing, so the caller falls back instead of connecting
/// somewhere unchosen.
fn lane_template_url(script: &std::path::Path) -> Option<String> {
    let out = std::process::Command::new(script).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let first = String::from_utf8_lossy(&out.stdout);
    let first = first.lines().next().map(str::trim).unwrap_or("");
    (!first.is_empty()).then(|| first.to_string())
}

/// Whether a template's stamp names the current DDL fingerprint.
fn template_is_current(template: &str, stamp: Option<&str>, current: &str) -> Result<(), String> {
    match stamp.and_then(|s| s.strip_prefix("ddl-fingerprint:")) {
        Some(stamped) if stamped == current => Ok(()),
        Some(stamped) => Err(format!(
            "{template} is behind the DDL tree (stamped {stamped}, tree is {current}): \
             run `make test-template` (#142)"
        )),
        None => Err(format!(
            "{template} carries no DDL fingerprint, so it may be behind the DDL tree: \
             run `make test-template` (#142)"
        )),
    }
}

/// Run statements against the maintenance database from synchronous code — a
/// thread-local destructor — on a thread and runtime of their own.
fn on_admin_blocking(admin_url: &str, sqls: Vec<String>) -> Result<(), String> {
    let admin_url = admin_url.to_string();
    std::thread::spawn(move || -> Result<(), String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async {
            let mut c = PgConnection::connect(&admin_url).await.map_err(|e| e.to_string())?;
            for sql in sqls {
                c.execute(sql.as_str()).await.map_err(|e| e.to_string())?;
            }
            Ok(())
        })
    })
    .join()
    .map_err(|_| "admin thread panicked".to_string())?
}

/// The creation time a clone's name carries.
fn created_at(name: &str) -> Option<u64> {
    name.strip_prefix(PREFIX)?.split('_').next()?.parse().ok()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The database a connection URL names: its last path segment, before `?`.
fn database_of(url: &str) -> Option<String> {
    let path = url.split('?').next()?;
    let db = path.rsplit('/').next()?;
    (!db.is_empty() && path.contains("://") && path.matches('/').count() >= 3)
        .then(|| db.to_string())
}

/// `url` pointed at `database`, keeping host, credentials and query.
fn with_database(url: &str, database: &str) -> String {
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (url, None),
    };
    let stem = path.rsplit_once('/').map(|(s, _)| s).unwrap_or(path);
    match query {
        Some(q) => format!("{stem}/{database}?{q}"),
        None => format!("{stem}/{database}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_is_repointed_at_another_database_keeping_everything_else() {
        assert_eq!(
            with_database("postgresql://u:p@localhost:5432/sensei_test", "x"),
            "postgresql://u:p@localhost:5432/x"
        );
        assert_eq!(
            with_database("postgresql://localhost:5432/sensei_test?sslmode=disable", "x"),
            "postgresql://localhost:5432/x?sslmode=disable"
        );
        assert_eq!(
            database_of("postgresql://localhost:5432/sensei_test?a=b").as_deref(),
            Some("sensei_test")
        );
        assert_eq!(database_of("postgresql://localhost:5432"), None);
    }

    #[test]
    fn only_a_clone_older_than_the_cutoff_is_stale() {
        assert_eq!(created_at(&format!("{PREFIX}1700000000_42_7")), Some(1_700_000_000));
        assert_eq!(created_at("sensei_test"), None, "the template is never a clone");
        assert_eq!(created_at(&format!("{PREFIX}notanumber_1_1")), None);
    }

    /// A clone whose process has exited is an orphan at once — up to a pool's
    /// worth of ready clones outlive every run, and waiting two hours for them
    /// would leave them in every listing.
    #[test]
    fn a_clone_of_an_exited_process_is_an_orphan_and_a_live_ones_is_not() {
        let mine = format!("{PREFIX}{}_{}_0", now_secs(), std::process::id());
        assert!(!is_orphan(&mine), "this process is alive");
        // pid 0 is never a test process; i32::MAX is beyond any real pid.
        let gone = format!("{PREFIX}{}_{}_0", now_secs(), i32::MAX);
        assert!(is_orphan(&gone), "no process has that pid");
        let old = format!("{PREFIX}1700000000_{}_0", std::process::id());
        assert!(is_orphan(&old), "older than the cutoff");
        assert!(!is_orphan("sensei_test"));
    }

    /// #142: a template behind the DDL tree fails the run up front, saying so,
    /// instead of every test failing inside a query on a missing view or seed.
    /// Each lane stamps its own template, so the refusal names the template it
    /// checked — a bare `sensei_test` would send a lane owner stamping a
    /// database their run never reads.
    #[test]
    fn a_template_stamped_for_another_tree_is_refused_by_name() {
        let template = "sensei_test_per_lane_test_db";
        assert!(template_is_current(template, Some("ddl-fingerprint:abc"), "abc").is_ok());
        let behind = template_is_current(template, Some("ddl-fingerprint:old"), "new").unwrap_err();
        assert!(
            behind.contains(template)
                && behind.contains("behind the DDL tree")
                && behind.contains("make test-template"),
            "{behind}"
        );
        let unstamped = template_is_current(template, None, "new").unwrap_err();
        assert!(
            unstamped.contains(template) && unstamped.contains("make test-template"),
            "{unstamped}"
        );
        let foreign = template_is_current(template, Some("some other comment"), "new").unwrap_err();
        assert!(foreign.contains(template) && foreign.contains("make test-template"), "{foreign}");
    }

    /// The default template URL comes from the lane script — a stub printing
    /// one resolves, a failing or missing script resolves to nothing (the
    /// caller falls back to the shared template), never to a guess.
    #[test]
    #[cfg(unix)]
    fn the_lane_template_url_comes_from_the_lane_script_or_nothing() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let printing = dir.path().join("lane-ok.sh");
        std::fs::write(&printing, "#!/bin/sh\necho postgresql://localhost:5432/sensei_test_demo\n")
            .unwrap();
        std::fs::set_permissions(&printing, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            lane_template_url(&printing).as_deref(),
            Some("postgresql://localhost:5432/sensei_test_demo")
        );
        let failing = dir.path().join("lane-fail.sh");
        std::fs::write(&failing, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(lane_template_url(&failing), None);
        assert_eq!(lane_template_url(&dir.path().join("missing.sh")), None);
    }
}
