//! Single source of truth for sensei configuration.
//!
//! Every component that needs configuration (daemon port, DB name, directory)
//! should derive those values from [`SenseiConfig::from_env()`] rather than
//! implementing its own env-var reading.
//!
//! All three dependents — Tauri sidecar, bootstrap crate, and senseid daemon —
//! already depend on this crate, so importing from here creates no new edges.
//!
//! ## Mode
//!
//! Sensei has a single mode now: port 7744, `sensei` database, `~/.sensei/`.
//! The previous `dev` Cargo feature (port 7745, `sensei_dev` DB, `~/.sensei-dev/`)
//! has been removed — developers iterate against the production install. If a
//! clean slate is needed, drop and re-create the DB.
//!
//! The one remaining knob: `SENSEI_DDL_DIR=/path/to/database` overrides the
//! schema compiled into the binary, so DDL changes can be tested locally
//! before they ship.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// ── Project-wide constants ────────────────────────────────────────────────────

/// GitHub organization that owns all sensei repositories.
pub const GITHUB_ORG: &str = "sensei-hq";

/// GitHub repository name for the main sensei project.
pub const GITHUB_REPO: &str = "sensei";

/// Homebrew tap slug used in install/reinstall messages.
pub const BREW_TAP: &str = "sensei-hq/tap/sensei";

/// Where users report problems (the app's Help → Report issue). The source repo
/// is private, so its issues page 404s for users; the public, binaries-only
/// releases repo carries the issue tracker instead (#538).
pub const REPORT_ISSUE_URL: &str = "https://github.com/sensei-hq/sensei-releases/issues";

/// Latest public release (binaries only). Remedies that send users to download
/// a build point here, never at the private source repo's releases (#538).
pub const RELEASES_LATEST_URL: &str =
    "https://github.com/sensei-hq/sensei-releases/releases/latest";

// ── Binary names ──────────────────────────────────────────────────────────────
//
// Exposed as `const &str` so they can be used at attribute/macro time
// (e.g. clap's `#[command(name = SENSEI_BIN, ...)]`).

/// `sensei` CLI binary name.
pub const SENSEI_BIN: &str = "sensei";

/// `senseid` daemon binary name.
pub const SENSEID_BIN: &str = "senseid";

/// `sensei-mcp` server binary name.
pub const SENSEI_MCP_BIN: &str = "sensei-mcp";

/// MCP server registry key. Used by sensei CLI and senseid daemon when
/// registering/removing the MCP entry in ACP configs (Claude Code, Cursor, …).
pub const MCP_REGISTRY_KEY: &str = "sensei";

/// Homebrew tap repository slug (for reference/logging).
pub const HOMEBREW_TAP_REPO: &str = "sensei-hq/homebrew-tap";

/// Base raw-content URL for the marketplace repository.
/// Append `/{path}` to download individual files.
pub const MARKETPLACE_RAW_URL: &str =
    "https://raw.githubusercontent.com/sensei-hq/marketplace/main";

/// Marketplace repository slug (for `claude plugin add`).
pub const MARKETPLACE_REPO: &str = "sensei-hq/marketplace";

/// Candidate paths for the Homebrew binary (Apple Silicon first, Intel fallback).
pub const BREW_PATHS: [&str; 2] = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"];

/// Full GitHub URL for the Homebrew tap repository.
pub const HOMEBREW_TAP_URL: &str = "https://github.com/sensei-hq/homebrew-tap";

// ── Service ports ─────────────────────────────────────────────────────────────

/// Default daemon port.
pub const DAEMON_PORT: u16 = 7744;

/// Default Ollama port.
pub const OLLAMA_PORT: u16 = 11434;

/// sensei's Postgres port when `PGPORT` does not say otherwise
/// (sensei-hq/sensei#2). On Windows it is the `sensei-pg` container's host
/// port, clear of the 5432 a native Postgres install takes; elsewhere it is the
/// local server's own.
#[cfg(windows)]
pub const DEFAULT_POSTGRES_PORT: u16 = 55432;
#[cfg(not(windows))]
pub const DEFAULT_POSTGRES_PORT: u16 = 5432;

/// The port sensei's Postgres listens on: `PGPORT` from the environment or
/// `~/.sensei/.env`, else [`DEFAULT_POSTGRES_PORT`].
pub fn postgres_port() -> Result<u16, String> {
    port_from(crate::credentials::current(crate::credentials::PGPORT)?)
}

fn port_from(value: Option<String>) -> Result<u16, String> {
    let Some(v) = value else { return Ok(DEFAULT_POSTGRES_PORT) };
    match v.trim().parse::<u16>() {
        Ok(port) if port != 0 => Ok(port),
        _ => Err(format!("PGPORT={v} is not a port number (1-65535)")),
    }
}

/// The URL of database `db_name` on sensei's Postgres, as the host reaches it.
/// It carries no credentials: clients read `PGUSER`/`PGPASSWORD` from the
/// environment ([`crate::credentials`]).
pub fn database_url(db_name: &str) -> Result<String, String> {
    Ok(database_url_on(postgres_port()?, db_name))
}

fn database_url_on(port: u16, db_name: &str) -> String {
    format!("postgresql://{POSTGRES_HOST}:{port}/{db_name}")
}
/// The host every sensei database URL names. On Windows, `127.0.0.1`:
/// `localhost` resolves to `::1` first, and a container engine's port forward
/// listens on IPv4 only, so each new connection waited ~2s for Windows to give
/// up on `::1`. The pool opens its 8 warm connections one after another inside
/// a 10s budget, so startup timed out and the daemon booted degraded.
#[cfg(windows)]
pub const POSTGRES_HOST: &str = "127.0.0.1";
#[cfg(not(windows))]
pub const POSTGRES_HOST: &str = "localhost";

// ── Database pool defaults ────────────────────────────────────────────────────

/// Maximum number of connections in the pool.
///
/// Sized to support a cores-scaled task-worker pool (see `senseid`'s
/// `resolve_worker_count`) plus headroom for the daemon's non-worker DB users —
/// the schedulers (metrics/analyzer/reconcile/pruners/advance_run/watchdog/
/// contribute), the relay loop, and transient HTTP handlers. Workers are capped
/// at `DB_POOL_MAX_CONNECTIONS - WORKER_DB_RESERVE`, leaving the reserve free for
/// those callers. The pool keeps `DB_POOL_MIN_CONNECTIONS` open at rest and grows
/// to this ceiling only under load, so it is modest when idle and stays well
/// under Postgres's default `max_connections = 100`.
pub const DB_POOL_MAX_CONNECTIONS: u32 = 24;

/// The warm floor: connections the pool keeps open at all times, even when fully
/// idle. The pool starts here, grows to [`DB_POOL_MAX_CONNECTIONS`] under load,
/// then reaps the extras back down to this floor after `DB_POOL_IDLE_TIMEOUT_SECS`
/// (sqlx never reaps below `min_connections`). A small floor avoids cold-connect
/// latency on the first queries after an idle spell while keeping the at-rest
/// process/memory count low — each idle backend maps `shared_buffers`, so fewer
/// idle backends means fewer postgres processes at rest. Must be ≤
/// `DB_POOL_MAX_CONNECTIONS`.
pub const DB_POOL_MIN_CONNECTIONS: u32 = 8;

/// How long (in seconds) a caller waits for a connection before giving up.
///
/// Scan tasks that time out are retried by the executor, so a short timeout
/// surfaces backpressure quickly instead of piling up waiters.
pub const DB_POOL_ACQUIRE_TIMEOUT_SECS: u64 = 10;

/// How long (in seconds) a connection handed back to the pool may take to
/// answer the ping that decides whether it is reused (#35).
///
/// sqlx pings every returned connection with no bound of its own. A connection
/// whose server vanished mid-statement (a Podman VM gone in a host sleep, its
/// forward still holding the socket) never answers, so without this bound the
/// release waits forever and its slot is never freed: the pool drains. Past it
/// the connection is dropped and its slot reopened. Must be shorter than
/// [`DB_POOL_ACQUIRE_TIMEOUT_SECS`], so a waiting caller still gets the slot.
pub const DB_POOL_RELEASE_PING_TIMEOUT_SECS: u64 = 5;

/// Pool-wide default `statement_timeout` (seconds) set on every pooled
/// connection at connect (#35 residual).
///
/// The release-ping bound frees slots whose *caller* gave up; a statement
/// still in flight on a half-open socket (host slept, VM gone behind its
/// forward) has no caller timeout and waits forever — the 26,000-113,850s
/// `slow statement` entries in the #35 evidence. The server-side bound
/// aborts it instead, so the slot returns within this long of the wake.
/// Jobs that legitimately run longer raise it per statement/transaction
/// with `SET LOCAL` (existing pattern: trackers 60s-tightened reads,
/// session_signals 120s). 300s matches the pool's idle/lifetime rhythm;
/// no in-tree statement approaches it.
pub const DB_STATEMENT_TIMEOUT_SECS: u64 = 300;

/// How often (in seconds) a running scheduled pass asks whether the database
/// server restarted under it (#35). A restart strands the pass's statements for
/// good, so this is how long a stranded pass can outlive the server it used.
pub const DB_RESTART_PROBE_EVERY_SECS: u64 = 60;

/// How long (in seconds) one restart probe may take before it counts as no
/// answer. The probe opens a fresh connection, which a vanished VM's port
/// forward accepts and then never answers.
pub const DB_RESTART_PROBE_TIMEOUT_SECS: u64 = 5;

/// How long (in seconds) one of a scheduled worker's own bookkeeping statements
/// (reading its schedule, recording a start, skip, overrun or run) may take
/// before it counts as failed (#35). Single-row statements, so a stranded one
/// is the only way to reach it.
pub const SCHEDULE_BOOKKEEPING_TIMEOUT_SECS: u64 = 30;

/// How long (in seconds) an idle connection is kept alive before being closed.
///
/// NOTE: this alone does not shrink the pool under a steady trickle of work.
/// sqlx keeps idle connections in a FIFO queue, so each acquire hands out the
/// *least-recently-returned* connection and pushes it to the back — every
/// connection is rotated and its `idle_since` reset. With the daemon's
/// schedulers ticking (advance_run 15s, watchdog 60s, reconcile 300s) no
/// connection ever accumulates a full idle period, so the reaper never fires.
/// [`DB_POOL_MAX_LIFETIME_SECS`] is what actually reclaims the pool.
pub const DB_POOL_IDLE_TIMEOUT_SECS: u64 = 300;

/// Absolute lifetime (in seconds) of a pooled connection, measured from when it
/// was opened — not from when it went idle.
///
/// This is the mechanism that returns the pool to its warm floor. Because the
/// age is absolute, nothing resets it (unlike `idle_since`, which sqlx's own
/// maintenance pass refreshes each time it puts a still-fresh connection back),
/// so expiry is guaranteed to fire regardless of traffic. When a connection
/// expires sqlx closes it and refills only up to `min_connections`, so a pool
/// that ballooned to [`DB_POOL_MAX_CONNECTIONS`] during a burst (e.g. the boot
/// metrics backfill) decays back to [`DB_POOL_MIN_CONNECTIONS`] once demand
/// drops, instead of holding its high-water mark for the life of the process.
///
/// Only idle connections are recycled — a checked-out connection is never
/// interrupted mid-query; it is retired when it returns to the pool. Five
/// minutes keeps the reclaim prompt while holding reconnect churn to a handful
/// per minute (a local TCP connect plus the `after_connect` search_path SET).
pub const DB_POOL_MAX_LIFETIME_SECS: u64 = 300;

/// Configuration for all sensei components.
///
/// Default: production install — port 7744, DB `sensei`, dir `~/.sensei/`.
///
/// Set `SENSEI_INSTANCE=<name>` at runtime to derive an isolated DB + data
/// directory + daemon port (DB becomes `sensei_<name>`, dir becomes
/// `~/.sensei-<name>/`, port becomes the name's derived port — see
/// [`daemon_port_for_instance`]). That is what lets an instance daemon run
/// alongside the prod daemon on the same machine. Used by e2e tests to
/// avoid clobbering the user's real `sensei` DB and port; set
/// `SENSEI_INSTANCE=e2e` and the daemon talks to a throw-away `sensei_e2e`
/// DB in `~/.sensei-e2e/` on 7746.
/// The real install's data directory, under the home directory.
const DEFAULT_DIR_SUFFIX: &str = ".sensei";

/// The daemon port for an instance name. No instance (or empty) is the
/// production port (7744); `e2e` is pinned at 7746 (the TS harness
/// hardcodes the same number); any other name hashes deterministically
/// into 18000..18899. Byte-exact matching: `"E2E"` is an unknown name.
/// Unknown-name port collisions are a known non-goal — only one named
/// instance runs at a time.
pub fn daemon_port_for_instance(name: Option<&str>) -> u16 {
    match name {
        None | Some("") => DAEMON_PORT,
        Some("e2e") => 7746,
        Some(other) => 18000 + (fnv1a_64(other.as_bytes()) % 900) as u16,
    }
}

/// FNV-1a, 64-bit, hand-rolled (no `fnv` dependency in this crate):
/// offset basis 14695981039346656037, prime 1099511628211, wrapping.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(1099511628211);
    }
    h
}

#[derive(Debug, Clone)]
pub struct SenseiConfig {
    pub daemon_port: u16,
    pub db_name: String,
    pub dir_suffix: String,
}

impl SenseiConfig {
    pub fn from_env() -> Self {
        let instance = std::env::var("SENSEI_INSTANCE").ok().filter(|s| !s.is_empty());
        let (db_name, dir_suffix) = match instance.as_deref() {
            Some(name) => (format!("sensei_{name}"), format!(".sensei-{name}")),
            None => ("sensei".to_string(), DEFAULT_DIR_SUFFIX.to_string()),
        };
        Self { daemon_port: daemon_port_for_instance(instance.as_deref()), db_name, dir_suffix }
    }

    /// This install's database URL ([`database_url`]). An error when `PGPORT`
    /// is not a port or `~/.sensei/.env` cannot be read.
    pub fn db_url(&self) -> Result<String, String> {
        database_url(&self.db_name)
    }

    /// True when this daemon runs against a THROWAWAY database and data dir
    /// (`SENSEI_INSTANCE` is set — `sensei_e2e` in `~/.sensei-e2e/`).
    ///
    /// The point of an instance is isolation, and isolation is only as good as
    /// the work that respects it. Boot work which reaches OUTSIDE the instance
    /// — reading the developer's real `~/.claude` transcripts, say — copies
    /// their data into the throwaway database and saturates the daemon doing
    /// it. MEASURED: an e2e boot enqueued **590 `ingest_capture` tasks** in the
    /// same second the port opened, and the first e2e specs then raced a
    /// daemon that was busy for minutes.
    pub fn is_isolated_instance(&self) -> bool {
        self.dir_suffix != DEFAULT_DIR_SUFFIX
    }

    /// Daemon base URL derived from the configured port.
    pub fn daemon_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.daemon_port)
    }

    /// Daemon binary name.
    pub fn daemon_binary(&self) -> &'static str {
        SENSEID_BIN
    }

    /// Sensei data directory (`~/.sensei/`).
    pub fn sensei_dir(&self) -> PathBuf {
        home_dir().join(&self.dir_suffix)
    }

    /// Log file path.
    pub fn log_path(&self) -> PathBuf {
        self.sensei_dir().join("senseid.log")
    }

    /// PID file path.
    pub fn pid_path(&self) -> PathBuf {
        self.sensei_dir().join("serve.pid")
    }

    /// Returns the sensei CLI binary name.
    pub fn sensei_binary(&self) -> &'static str {
        SENSEI_BIN
    }

    /// Returns the senseid daemon binary name.
    pub fn senseid_binary(&self) -> &'static str {
        SENSEID_BIN
    }

    /// Returns the sensei homebrew tap formula slug.
    pub fn sensei_tap_formula(&self) -> &'static str {
        BREW_TAP
    }

    /// Returns the bare brew formula name (no tap prefix). Matches the formula
    /// filename in `homebrew/Formula/` and the registered service name in the
    /// formula's `service do` block. Use with `brew services start <name>` /
    /// `brew services stop <name>` — the tap-qualified slug only works for
    /// `brew install`.
    pub fn brew_service_name(&self) -> &'static str {
        "sensei"
    }

    /// Returns the full `brew install <formula>` script. Suitable for direct
    /// copy/paste in a shell or for display in a [`Remedy`].
    pub fn brew_install_script(&self) -> String {
        format!("brew install {}", self.sensei_tap_formula())
    }

    /// Returns the sensei-mcp binary name.
    pub fn sensei_mcp_binary(&self) -> &'static str {
        SENSEI_MCP_BIN
    }

    /// Returns the MCP registry key.
    pub fn mcp_registry_key(&self) -> &'static str {
        MCP_REGISTRY_KEY
    }

    /// A local schema directory that replaces the embedded one: set
    /// `SENSEI_DDL_DIR=/abs/path/to/database` to deploy DDL you are iterating
    /// on. Read at runtime, so one binary supports both flows. `None` (the
    /// default) deploys the schema compiled into this binary
    /// ([`crate::schema`]).
    pub fn db_schema_override(&self) -> Option<String> {
        std::env::var("SENSEI_DDL_DIR").ok().filter(|s| !s.is_empty())
    }

    /// Where the embedded schema for `version` is written before a deploy.
    pub fn embedded_schema_dir(&self, version: &str) -> PathBuf {
        self.sensei_dir().join("schema").join(format!("v{version}"))
    }
}

/// Where the indexer's compiler engines' npm packages live
/// (`~/.sensei/engines`). Machine-wide, like rustup's components: an instance
/// (`SENSEI_INSTANCE`) reads the real install's rather than its own.
pub fn engines_dir() -> PathBuf {
    home_dir().join(DEFAULT_DIR_SUFFIX).join("engines")
}

/// User's home directory.
///
/// Panics if no home is set (see [`try_home_dir`]) — we cannot safely fall
/// back to a temp dir because that would silently write config/data files in
/// the wrong location.
pub fn home_dir() -> PathBuf {
    try_home_dir().expect("no home directory: neither HOME nor (on Windows) USERPROFILE is set")
}

/// User's home directory, or `None` when none is set: `HOME` first on every
/// platform (tests sandbox through it, and Git Bash sets it), then the profile
/// directory (`USERPROFILE`) on Windows, where `HOME` is normally unset.
pub fn try_home_dir() -> Option<PathBuf> {
    home_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

fn home_from(
    home: Option<std::ffi::OsString>,
    userprofile: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let set = |v: Option<std::ffi::OsString>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    set(home).or_else(|| if cfg!(windows) { set(userprofile) } else { None })
}

// ── Local config file ─────────────────────────────────────────────────────────

/// Contents of `~/.sensei/config.json`.
///
/// Single source of truth for persisted local state shared between the daemon
/// and the CLI. Read/write via [`SenseiLocalConfig::load`] and
/// [`SenseiLocalConfig::save`].
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SenseiLocalConfig {
    /// Set to `true` after the user completes their first `sensei init`.
    #[serde(default)]
    pub user_scope_configured: bool,

    /// IDs of assistants that have been successfully configured (e.g. `"claude-code"`).
    #[serde(default)]
    pub configured_assistants: Vec<String>,

    /// Installed marketplace version string (e.g. `"0.3.1"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace_version: Option<String>,

    /// The dōjō site this machine signs in to and syncs with.
    ///
    /// One setting, deliberately: sign-in runs through dōjō's `/v1/auth/cli/*`
    /// endpoints, so the daemon needs no identity-provider URL and no key of its
    /// own. Those are dōjō's business and can change without touching an
    /// installed machine.
    ///
    /// Persisted rather than read from the environment because the daemon runs
    /// under `brew services`, which does NOT inherit a login shell — a value
    /// exported in a shell profile is invisible to it, which is how auth came to
    /// report "not configured" on installed machines while working in dev.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dojo_url: Option<String>,
}

/// Read a file the caller is about to rewrite (D83 batch A): `None` when it does
/// not exist, its content when it reads, and the error otherwise — a file that
/// exists but cannot be read is never treated as absent and overwritten.
pub fn read_existing(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl SenseiLocalConfig {
    /// Load from `<sensei_dir>/config.json`. Returns `Default` if the file is
    /// missing or cannot be parsed — config errors are non-fatal.
    pub fn load(sensei_dir: &Path) -> Self {
        let path = sensei_dir.join("config.json");
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Load for a write (D83 batch A): a missing file is the defaults, but one
    /// that cannot be read or parsed is an error — never defaults that a save
    /// would write back over the user's settings.
    pub fn try_load(sensei_dir: &Path) -> Result<Self, String> {
        let path = sensei_dir.join("config.json");
        match read_existing(&path).map_err(|e| format!("read {}: {e}", path.display()))? {
            None => Ok(Self::default()),
            Some(s) => {
                serde_json::from_str(&s).map_err(|e| format!("parse {}: {e}", path.display()))
            }
        }
    }

    /// Load, change and save in one step, refusing — and leaving the file as it
    /// is — when the existing file cannot be read or parsed (D83 batch A). The
    /// one way to write the file: `save` is private, so no writer can load
    /// leniently and save the defaults back.
    pub fn update(sensei_dir: &Path, change: impl FnOnce(&mut Self)) -> Result<(), String> {
        let mut cfg = Self::try_load(sensei_dir)?;
        change(&mut cfg);
        cfg.save(sensei_dir)
    }

    /// Save to `<sensei_dir>/config.json`, creating the directory if needed.
    fn save(&self, sensei_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(sensei_dir).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(sensei_dir.join("config.json"), json).map_err(|e| e.to_string())
    }
}

/// How many days of rolling daemon log files to keep.
///
/// Deliberately far shorter than the 30/90-day DATABASE retentions: those hold
/// rows someone queries, this holds raw trace text nobody reads after the
/// incident. Measured 2026-09-30: an unrotated daemon log reached **20 GB**.
pub const DEFAULT_LOG_RETENTION_DAYS: i32 = 7;

/// Read a positive whole number from a config/env string, falling back to
/// `default`. Missing, unparseable, zero and negative all take the default —
/// a retention of 0 would mean "delete everything", which is never what an
/// absent or fat-fingered setting intended.
///
/// THE ONE COPY. This existed three times over (`log_pruner::parse_retention`,
/// `activity_pruner::parse_retention`, `activity_pruner::parse_positive`) with
/// identical bodies; adding a fourth for log-file retention is what prompted
/// lifting it here, into the crate both pruners already depend on.
pub fn positive_or(value: Option<String>, default: i32) -> i32 {
    value.and_then(|v| v.trim().parse::<i32>().ok()).filter(|n| *n > 0).unwrap_or(default)
}

/// Default transcript retention horizon (#54), in days.
pub const DEFAULT_TRANSCRIPT_RETAIN_DAYS: i32 = 45;
/// Hard floor for transcript retention, in days. Configurable above
/// this (per workspace/ACP), never below: ACP providers rotate their
/// own session files on their own schedules (often ~30d), and the
/// facet/mentor analysis windows need 30+ days of history — a shorter
/// configured value would silently starve them.
pub const TRANSCRIPT_RETENTION_FLOOR_DAYS: i32 = 45;

/// Transcript retention in days from a config string: positive values
/// honoured but clamped up to [`TRANSCRIPT_RETENTION_FLOOR_DAYS`];
/// missing/unparseable/zero/negative take the default (which is the
/// floor). One copy, like [`positive_or`] — pruners and ACP config
/// writers both read it so the floor cannot drift between them.
pub fn transcripts_retain_days(value: Option<String>) -> i32 {
    positive_or(value, DEFAULT_TRANSCRIPT_RETAIN_DAYS).max(TRANSCRIPT_RETENTION_FLOOR_DAYS)
}

#[cfg(test)]
mod tests {

    // ── D83 batch A: a failed read never becomes defaults written back ──────

    #[test]
    fn read_existing_tells_missing_from_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_existing(&dir.path().join("absent.json")).unwrap(), None);
        std::fs::write(dir.path().join("here.json"), "{}").unwrap();
        assert_eq!(read_existing(&dir.path().join("here.json")).unwrap().as_deref(), Some("{}"));
        // A directory where the file should be: it exists and cannot be read.
        std::fs::create_dir(dir.path().join("dir.json")).unwrap();
        assert!(
            read_existing(&dir.path().join("dir.json")).is_err(),
            "unreadable is an error, not absent"
        );
    }

    #[test]
    fn try_load_refuses_a_corrupt_config() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            SenseiLocalConfig::try_load(dir.path()).unwrap().dojo_url,
            None,
            "missing: the defaults"
        );
        std::fs::write(dir.path().join("config.json"), "{ not json").unwrap();
        assert!(
            SenseiLocalConfig::try_load(dir.path()).is_err(),
            "corrupt: an error, not the defaults"
        );
    }

    /// Audit rows 9-11: a corrupt config.json was loaded as the defaults and the
    /// writers saved them back, erasing dojo_url and configured_assistants.
    #[test]
    fn update_leaves_a_corrupt_config_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{ \"dojo_url\": \"https://dojo\", oops").unwrap();
        let before = std::fs::read(&path).unwrap();
        let r = SenseiLocalConfig::update(dir.path(), |c| c.user_scope_configured = true);
        assert!(r.is_err(), "a corrupt file is refused");
        assert_eq!(std::fs::read(&path).unwrap(), before, "and left byte for byte");
    }

    #[test]
    fn update_keeps_what_it_did_not_change() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), "{ \"dojo_url\": \"https://dojo\" }")
            .unwrap();
        SenseiLocalConfig::update(dir.path(), |c| c.user_scope_configured = true).unwrap();
        let after = SenseiLocalConfig::try_load(dir.path()).unwrap();
        assert_eq!(
            (after.dojo_url.as_deref(), after.user_scope_configured),
            (Some("https://dojo"), true)
        );
        let fresh = tempfile::tempdir().unwrap();
        SenseiLocalConfig::update(fresh.path(), |c| c.user_scope_configured = true).unwrap();
        assert!(
            SenseiLocalConfig::try_load(fresh.path()).unwrap().user_scope_configured,
            "missing: created"
        );
    }

    /// A retention setting must never be able to mean "keep nothing".
    ///
    /// Zero and negative take the default rather than being honoured: an absent
    /// or fat-fingered value must not silently become "delete everything", and
    /// that is the whole reason this is a filter and not a plain parse.
    ///
    /// Breaking mutation: drop the `.filter(|n| *n > 0)` — `Some("0")` then
    /// returns 0 and every pruner deletes its entire table on the next tick.
    #[test]
    fn a_retention_setting_can_never_mean_keep_nothing() {
        use super::positive_or;
        assert_eq!(positive_or(None, 7), 7, "absent takes the default");
        assert_eq!(positive_or(Some("".into()), 7), 7, "empty takes the default");
        assert_eq!(positive_or(Some("nope".into()), 7), 7, "unparseable takes the default");
        assert_eq!(positive_or(Some("0".into()), 7), 7, "ZERO must not mean keep nothing");
        assert_eq!(positive_or(Some("-3".into()), 7), 7, "negative must not mean keep nothing");

        assert_eq!(positive_or(Some("14".into()), 7), 14, "a positive value is honoured");
        assert_eq!(positive_or(Some("  14  ".into()), 7), 14, "surrounding space is trimmed");
    }

    /// #54: transcript retention is configurable but never below the
    /// 45-day floor — a shorter setting would let ACP-side rotation
    /// win over the analysis windows that need the history.
    #[test]
    fn transcript_retention_defaults_and_floors_at_45() {
        use super::transcripts_retain_days;
        assert_eq!(transcripts_retain_days(None), 45, "absent takes the default");
        assert_eq!(transcripts_retain_days(Some("0".into())), 45, "zero takes the default");
        assert_eq!(
            transcripts_retain_days(Some("nope".into())),
            45,
            "unparseable takes the default"
        );
        assert_eq!(transcripts_retain_days(Some("30".into())), 45, "below floor clamps up");
        assert_eq!(transcripts_retain_days(Some("45".into())), 45);
        assert_eq!(transcripts_retain_days(Some("90".into())), 90, "above floor is honoured");
    }

    use super::*;

    // These assertions pin a compile-time CONTRACT between two consts (a regression
    // guard if either is edited), so a constant condition is the point — not a bug.
    #[allow(clippy::assertions_on_constants)]
    #[test]
    fn pool_warm_floor_is_below_the_ceiling() {
        // sqlx rejects a pool with min_connections > max_connections at build
        // time, and a floor that swallows the whole pool would leave no elastic
        // headroom. Keep the warm floor a strict, non-zero fraction of the max.
        assert!(
            DB_POOL_MIN_CONNECTIONS >= 1,
            "keep a warm floor so first queries don't cold-connect"
        );
        assert!(
            DB_POOL_MIN_CONNECTIONS < DB_POOL_MAX_CONNECTIONS,
            "warm floor ({DB_POOL_MIN_CONNECTIONS}) must leave room to grow up to the ceiling ({DB_POOL_MAX_CONNECTIONS})"
        );
    }

    #[allow(clippy::assertions_on_constants)]
    #[test]
    fn pool_max_lifetime_drives_prompt_reclaim() {
        // sqlx runs its pool maintenance pass every `min(max_lifetime,
        // idle_timeout)`, and only `max_lifetime` can actually retire a
        // connection under steady traffic (see the const docs). Keeping the
        // lifetime at or below the idle timeout is therefore what guarantees the
        // pool decays from the ceiling back to the warm floor promptly. If this
        // is ever raised above the idle timeout, reclaim slows to the new
        // lifetime and the pool goes back to holding its high-water mark.
        assert!(
            DB_POOL_MAX_LIFETIME_SECS <= DB_POOL_IDLE_TIMEOUT_SECS,
            "max_lifetime ({DB_POOL_MAX_LIFETIME_SECS}s) must be <= idle_timeout ({DB_POOL_IDLE_TIMEOUT_SECS}s) so it drives the maintenance period"
        );
        // A stranded connection's slot must come back while a caller can still
        // be waiting for it (#35).
        assert!(
            DB_POOL_RELEASE_PING_TIMEOUT_SECS < DB_POOL_ACQUIRE_TIMEOUT_SECS,
            "release ping ({DB_POOL_RELEASE_PING_TIMEOUT_SECS}s) must be shorter than the acquire timeout ({DB_POOL_ACQUIRE_TIMEOUT_SECS}s)"
        );
        // A restart probe has to finish before the next one is due (#35).
        assert!(
            DB_RESTART_PROBE_TIMEOUT_SECS < DB_RESTART_PROBE_EVERY_SECS,
            "restart probe ({DB_RESTART_PROBE_TIMEOUT_SECS}s) must be shorter than its period ({DB_RESTART_PROBE_EVERY_SECS}s)"
        );
        // A connection has to outlive the wait for one, or a caller could be
        // handed a connection that is already due for retirement.
        assert!(
            DB_POOL_MAX_LIFETIME_SECS > DB_POOL_ACQUIRE_TIMEOUT_SECS,
            "max_lifetime ({DB_POOL_MAX_LIFETIME_SECS}s) must exceed the acquire timeout ({DB_POOL_ACQUIRE_TIMEOUT_SECS}s)"
        );
    }

    #[test]
    fn config_instance_override_and_defaults() {
        // Combined into one test because cargo runs tests in parallel and
        // these branches all mutate the shared SENSEI_INSTANCE env var.
        // Same pattern as `db_schema_source_default_and_override`.
        //
        // SAFETY: process-global env mutation. Safe here because no other
        // test in this binary reads SENSEI_INSTANCE and the var is cleared
        // before returning.

        // 1. Default — no env var set.
        unsafe {
            std::env::remove_var("SENSEI_INSTANCE");
        }
        let cfg = SenseiConfig::from_env();
        assert_eq!(cfg.daemon_port, 7744);
        assert_eq!(cfg.db_name, "sensei");
        assert_eq!(cfg.dir_suffix, ".sensei");
        assert!(!cfg.is_isolated_instance(), "the real install is not an instance");
        assert_eq!(engines_dir(), cfg.sensei_dir().join("engines"));

        // 2. Override — SENSEI_INSTANCE=e2e.
        unsafe {
            std::env::set_var("SENSEI_INSTANCE", "e2e");
        }
        let cfg = SenseiConfig::from_env();
        assert_eq!(cfg.db_name, "sensei_e2e", "DB derived from instance");
        assert_eq!(cfg.dir_suffix, ".sensei-e2e", "dir derived from instance");
        assert!(
            cfg.is_isolated_instance(),
            "an instance runs against a THROWAWAY db + data dir, and work that \
             reaches outside them (reading the developer's real transcripts) \
             must be able to ask"
        );
        assert_eq!(cfg.db_name, "sensei_e2e", "db_url() names db_name");
        // The port IS instance-scoped (core #2's sibling gap): the e2e
        // daemon binds 7746 so it coexists with the prod daemon.
        assert_eq!(cfg.daemon_port, 7746);
        // Nor are the engines: like rustup's components they belong to the
        // machine, so an instance reads the real install's.
        assert_eq!(engines_dir(), home_dir().join(".sensei").join("engines"));

        // 3. Empty value — falls back to default.
        unsafe {
            std::env::set_var("SENSEI_INSTANCE", "");
        }
        let cfg = SenseiConfig::from_env();
        assert_eq!(cfg.db_name, "sensei", "empty instance falls back to default");
        assert_eq!(cfg.dir_suffix, ".sensei");

        unsafe {
            std::env::remove_var("SENSEI_INSTANCE");
        }
    }

    #[test]
    fn daemon_port_for_instance_derives_per_instance_ports() {
        // No instance (or empty) is prod.
        assert_eq!(daemon_port_for_instance(None), 7744);
        assert_eq!(daemon_port_for_instance(Some("")), 7744);
        // The e2e instance is pinned (the TS harness hardcodes the same number).
        assert_eq!(daemon_port_for_instance(Some("e2e")), 7746);
        // Unknown names: deterministic, reserved block, never prod.
        let a = daemon_port_for_instance(Some("whatever"));
        assert!((18000..=18899).contains(&a) && a != 7744, "got {a}");
        assert_eq!(daemon_port_for_instance(Some("whatever")), a, "same name, same port");
        // Byte-exact: "E2E" is an unknown name, not the pinned one.
        assert_ne!(daemon_port_for_instance(Some("E2E")), 7746);
    }

    #[test]
    fn home_from_prefers_home() {
        let h = home_from(Some("/home/ana".into()), Some(r"C:\Users\ana".into()));
        assert_eq!(h, Some(PathBuf::from("/home/ana")));
    }

    #[test]
    fn home_from_falls_back_to_the_profile_dir_on_windows_only() {
        let h = home_from(None, Some(r"C:\Users\ana".into()));
        if cfg!(windows) {
            assert_eq!(h, Some(PathBuf::from(r"C:\Users\ana")));
        } else {
            assert_eq!(h, None);
        }
    }

    #[test]
    fn home_from_treats_empty_as_unset() {
        assert_eq!(home_from(Some("".into()), Some("".into())), None);
    }

    #[test]
    fn home_dir_is_not_empty() {
        let h = home_dir();
        assert!(!h.as_os_str().is_empty());
    }

    #[test]
    fn windows_defaults_to_a_port_clear_of_a_native_postgres() {
        let expected = if cfg!(windows) { 55432 } else { 5432 };
        assert_eq!(DEFAULT_POSTGRES_PORT, expected);
    }

    #[test]
    fn pgport_overrides_the_default_and_a_bad_one_is_an_error_naming_it() {
        assert_eq!(port_from(None), Ok(DEFAULT_POSTGRES_PORT));
        assert_eq!(port_from(Some("6543".into())), Ok(6543));
        assert_eq!(port_from(Some(" 6543 ".into())), Ok(6543));
        for bad in ["abc", "0", "70000", ""] {
            let err = port_from(Some(bad.into())).unwrap_err();
            assert!(err.contains(&format!("PGPORT={bad}")), "{err}");
        }
    }

    #[test]
    fn the_database_url_names_the_port() {
        assert_eq!(
            database_url_on(55432, "sensei"),
            format!("postgresql://{POSTGRES_HOST}:55432/sensei")
        );
    }

    #[test]
    fn port_constants() {
        assert_eq!(DAEMON_PORT, 7744);
        assert_eq!(OLLAMA_PORT, 11434);
    }

    #[test]
    fn windows_names_ipv4_loopback_so_no_connection_waits_on_ipv6() {
        let expected = if cfg!(windows) { "127.0.0.1" } else { "localhost" };
        assert_eq!(POSTGRES_HOST, expected);
        let url = database_url_on(5432, "sensei");
        assert!(url.starts_with(&format!("postgresql://{expected}:5432/")), "{url}");
    }

    #[test]
    fn binary_names() {
        let cfg = SenseiConfig::from_env();
        assert_eq!(cfg.sensei_binary(), "sensei");
        assert_eq!(cfg.senseid_binary(), "senseid");
        assert_eq!(cfg.sensei_mcp_binary(), "sensei-mcp");
    }

    #[test]
    fn const_binary_names_match_accessors() {
        let cfg = SenseiConfig::from_env();
        assert_eq!(SENSEI_BIN, cfg.sensei_binary());
        assert_eq!(SENSEID_BIN, cfg.senseid_binary());
        assert_eq!(SENSEI_MCP_BIN, cfg.sensei_mcp_binary());
    }

    #[test]
    fn sensei_tap_formula_is_prod_tap() {
        let cfg = SenseiConfig::from_env();
        assert_eq!(cfg.sensei_tap_formula(), "sensei-hq/tap/sensei");
    }

    #[test]
    fn brew_install_script_has_no_head_flag() {
        let cfg = SenseiConfig::from_env();
        let script = cfg.brew_install_script();
        assert_eq!(script, "brew install sensei-hq/tap/sensei");
        assert!(!script.contains("--HEAD"));
    }

    #[test]
    fn users_report_issues_on_the_public_releases_repo_not_the_private_source() {
        // sensei-hq/sensei is private: its issues page 404s for users (#538).
        assert_eq!(REPORT_ISSUE_URL, "https://github.com/sensei-hq/sensei-releases/issues");
    }

    #[test]
    fn mcp_registry_key_is_sensei() {
        let cfg = SenseiConfig::from_env();
        assert_eq!(MCP_REGISTRY_KEY, "sensei");
        assert_eq!(cfg.mcp_registry_key(), "sensei");
    }

    #[test]
    fn db_schema_source_default_and_override() {
        // Combined into one test because cargo runs tests in parallel by
        // default and these two cases both mutate the shared SENSEI_DDL_DIR
        // env var. Splitting them caused intermittent failures where the
        // "default" test would see the env var set by the "override" test.
        // Each branch sets/clears the env var in the order it expects.
        //
        // SAFETY: process-global env mutation. Safe here because no other
        // test in this binary reads SENSEI_DDL_DIR and the var is cleared
        // before returning.

        unsafe {
            std::env::remove_var("SENSEI_DDL_DIR");
        }
        let cfg = SenseiConfig::from_env();
        assert_eq!(
            cfg.db_schema_override(),
            None,
            "default → no override: the embedded schema is used",
        );
        assert_eq!(
            cfg.embedded_schema_dir("1.2.3"),
            cfg.sensei_dir().join("schema").join("v1.2.3"),
            "embedded schema is written per version under the sensei dir",
        );

        unsafe {
            std::env::set_var("SENSEI_DDL_DIR", "/tmp/test-ddl");
        }
        let cfg = SenseiConfig::from_env();
        assert_eq!(
            cfg.db_schema_override().as_deref(),
            Some("/tmp/test-ddl"),
            "SENSEI_DDL_DIR set → override path",
        );

        unsafe {
            std::env::remove_var("SENSEI_DDL_DIR");
        }
    }
}
