//! The `sensei-pg` Postgres container on Windows (#505, design D3).
//!
//! On Windows, Postgres is the `pgvector/pgvector:pg17` image in a container
//! named `sensei-pg`, published on 5432 with a named data volume. The
//! Postgres command-line tools the database setup uses (`psql`, `createdb`,
//! `pg_isready`) run inside it with `docker exec`, so the host needs none of
//! them; [`pg_tool`] is the one place that decides. The daemon connects to the
//! published port and never starts or stops the container — `sensei doctor
//! --fix` does.

use crate::process_util::{TimedOutcome, output_with_timeout};
use std::process::Command;
use std::time::Duration;

pub const CONTAINER: &str = "sensei-pg";
/// Fully qualified: Podman refuses a short name it cannot resolve without a
/// prompt, and Docker reads `docker.io/` as its default anyway.
pub const IMAGE: &str = "docker.io/pgvector/pgvector:pg17";
pub const VOLUME: &str = "sensei-pgdata";

/// A Postgres client tool, ready for its arguments: the host's own on macOS
/// and Linux, the container's on Windows.
///
/// In the container the user goes on the command line (`-e PGUSER=<user>`; a
/// user name is no secret) and the password through `docker`'s environment
/// (`-e PGPASSWORD` takes it from there), so it is never on a command line.
/// Both are read now ([`crate::credentials::current`]), not from what this
/// process loaded at startup.
pub fn pg_tool(tool: &str) -> Result<Command, String> {
    #[cfg(windows)]
    {
        use crate::credentials::{PGPASSWORD, PGUSER, current};
        let user = current(PGUSER)?.ok_or_else(|| format!("{PGUSER} is not set"))?;
        let password = current(PGPASSWORD)?.ok_or_else(|| format!("{PGPASSWORD} is not set"))?;
        let mut cmd = engine_cli()?;
        cmd.env(PGPASSWORD, password);
        cmd.args(exec_args(tool, &user));
        Ok(cmd)
    }
    #[cfg(not(windows))]
    crate::util::command_for(tool)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn exec_args(tool: &str, user: &str) -> Vec<String> {
    use crate::credentials::{PGPASSWORD, PGUSER};
    ["exec", "-e", &format!("{PGUSER}={user}"), "-e", PGPASSWORD, CONTAINER, tool]
        .map(String::from)
        .into()
}

/// `docker run` for a new container. The credentials are named, not valued:
/// `-e NAME` takes the value from the environment `docker` runs with.
pub fn run_args() -> Vec<String> {
    let mut args: Vec<String> =
        ["run", "-d", "--name", CONTAINER, "--restart", "unless-stopped"].map(String::from).into();
    args.extend(["-p".into(), format!("{port}:{port}", port = crate::config::POSTGRES_PORT)]);
    args.extend(["-v".into(), format!("{VOLUME}:/var/lib/postgresql/data")]);
    args.extend(["-e", "POSTGRES_USER", "-e", "POSTGRES_PASSWORD"].map(String::from));
    args.push(IMAGE.into());
    args
}

pub fn start_args() -> Vec<String> {
    ["start", CONTAINER].map(String::from).into()
}

/// The container engine's CLI, in order of preference: `docker` (Docker
/// Desktop, Rancher Desktop, or a Podman install that added the `docker`
/// alias), else `podman`. Both take the same arguments for everything here.
pub const ENGINE_CLIS: [&str; 2] = ["docker", "podman"];

pub fn engine_cli() -> Result<Command, String> {
    pick_engine_cli(crate::util::which_binary).map(Command::new)
}

fn pick_engine_cli(which: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    ENGINE_CLIS
        .iter()
        .find_map(|name| which(name))
        .ok_or_else(|| format!("neither {} is installed", ENGINE_CLIS.join(" nor ")))
}

/// One `docker` invocation's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `docker` with these arguments. `Err` when it could not run at all.
pub type Runner = fn(&[&str]) -> Result<Run, String>;

/// The real [`Runner`], bounded so a wedged engine cannot hang a health check.
pub fn docker(args: &[&str]) -> Result<Run, String> {
    let mut cmd = engine_cli()?;
    cmd.args(args);
    match output_with_timeout(cmd, Duration::from_secs(15)) {
        TimedOutcome::Done(o) => Ok(Run {
            ok: o.status.success(),
            stdout: String::from_utf8_lossy(&o.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
        }),
        TimedOutcome::TimedOut => Err(format!("docker {} timed out", args.join(" "))),
        TimedOutcome::Failed(e) => Err(format!("docker: {e}")),
    }
}

/// Where the container stands, checked in order: the CLI, the engine, the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// No `docker` to run.
    NoDocker(String),
    /// The CLI is there but its engine does not answer.
    EngineDown(String),
    Missing,
    Stopped,
    Running,
    /// Docker answered with something none of the above explains.
    Unknown(String),
}

pub fn state(run: Runner) -> State {
    if let Err(e) = run(&["--version"]) {
        return State::NoDocker(e);
    }
    // Plain `info`, judged by its exit code: Docker's and Podman's `info`
    // share no template field (`.ServerVersion` is Docker's alone), and both
    // exit non-zero when their engine does not answer.
    match run(&["info"]) {
        Ok(r) if r.ok => {}
        Ok(r) => return State::EngineDown(r.stderr),
        Err(e) => return State::EngineDown(e),
    }
    // `ps -a` rather than `inspect`: a missing container is then an empty
    // answer, not an error whose wording differs between Docker, Podman and
    // the tools that wrap them. The name filter is a pattern, so the exact
    // name is matched here.
    match run(&ps_args()) {
        Ok(r) if r.ok => container_state(&r.stdout),
        Ok(r) => State::Unknown(r.stderr),
        Err(e) => State::Unknown(e),
    }
}

fn ps_args() -> [&'static str; 6] {
    ["ps", "-a", "--filter", "name=sensei-pg", "--format", "{{.Names}}\t{{.State}}"]
}

/// The container's state from `ps` lines of `name<TAB>state`. A state is
/// `running`, or one of `created`/`exited`/`paused`/… — all not running.
fn container_state(ps: &str) -> State {
    let state = ps.lines().find_map(|line| {
        let (name, state) = line.split_once('\t')?;
        (name.trim() == CONTAINER).then(|| state.trim().to_ascii_lowercase())
    });
    match state.as_deref() {
        None => State::Missing,
        Some("running") => State::Running,
        Some(_) => State::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(stdout: &str) -> Result<Run, String> {
        Ok(Run { ok: true, stdout: stdout.into(), stderr: String::new() })
    }
    fn fail(stderr: &str) -> Result<Run, String> {
        Ok(Run { ok: false, stdout: String::new(), stderr: stderr.into() })
    }

    #[test]
    fn docker_is_preferred_over_podman() {
        let found = pick_engine_cli(|name| Some(format!("C:/bin/{name}.exe")));
        assert_eq!(found, Ok("C:/bin/docker.exe".into()));
    }

    #[test]
    fn podman_is_used_when_there_is_no_docker() {
        let found = pick_engine_cli(|name| (name == "podman").then(|| "C:/bin/podman.exe".into()));
        assert_eq!(found, Ok("C:/bin/podman.exe".into()));
    }

    #[test]
    fn with_neither_the_error_names_both() {
        assert_eq!(pick_engine_cli(|_| None), Err("neither docker nor podman is installed".into()));
    }

    #[test]
    fn no_docker_cli() {
        assert_eq!(
            state(|_| Err("docker not installed".into())),
            State::NoDocker("docker not installed".into())
        );
    }

    #[test]
    fn engine_not_running() {
        let s = state(|a| {
            if a[0] == "info" { fail("Cannot connect to the Docker daemon") } else { ok("") }
        });
        assert_eq!(s, State::EngineDown("Cannot connect to the Docker daemon".into()));
    }

    #[test]
    fn the_engine_check_asks_info_with_no_template_podman_cannot_evaluate() {
        let s = state(|a| match a {
            ["info"] => ok("host: ..."),
            ["info", ..] => fail("can't evaluate field ServerVersion in type system.infoReport"),
            ["ps", ..] => ok("sensei-pg\trunning"),
            _ => ok("podman version 5.3.1"),
        });
        assert_eq!(s, State::Running);
    }

    #[test]
    fn container_missing_is_an_empty_listing() {
        assert_eq!(state(|a| if a[0] == "ps" { ok("") } else { ok("27.0") }), State::Missing);
    }

    #[test]
    fn a_container_whose_name_only_contains_sensei_pg_is_not_it() {
        let s = state(|a| if a[0] == "ps" { ok("sensei-pg-old\trunning") } else { ok("27.0") });
        assert_eq!(s, State::Missing);
    }

    #[test]
    fn container_stopped() {
        for st in ["exited", "created", "paused", "Exited"] {
            let line = format!("sensei-pg\t{st}");
            assert_eq!(container_state(&line), State::Stopped, "{st}");
        }
    }

    #[test]
    fn container_running() {
        assert_eq!(
            state(|a| if a[0] == "ps" { ok("sensei-pg\trunning") } else { ok("27.0") }),
            State::Running
        );
        assert_eq!(container_state("other\texited\nsensei-pg\trunning\n"), State::Running);
    }

    #[test]
    fn a_failed_listing_is_unknown_not_missing() {
        let s = state(|a| if a[0] == "ps" { fail("permission denied") } else { ok("27.0") });
        assert_eq!(s, State::Unknown("permission denied".into()));
    }

    #[test]
    fn the_listing_asks_for_every_container_with_its_name_and_state() {
        assert_eq!(
            ps_args(),
            ["ps", "-a", "--filter", "name=sensei-pg", "--format", "{{.Names}}\t{{.State}}"]
        );
    }

    #[test]
    fn exec_names_the_user_and_takes_the_password_from_the_environment() {
        assert_eq!(
            exec_args("psql", "sensei"),
            ["exec", "-e", "PGUSER=sensei", "-e", "PGPASSWORD", "sensei-pg", "psql"]
        );
    }

    #[test]
    fn run_publishes_5432_with_a_named_volume_and_names_the_credentials() {
        assert_eq!(
            run_args(),
            [
                "run",
                "-d",
                "--name",
                "sensei-pg",
                "--restart",
                "unless-stopped",
                "-p",
                "5432:5432",
                "-v",
                "sensei-pgdata:/var/lib/postgresql/data",
                "-e",
                "POSTGRES_USER",
                "-e",
                "POSTGRES_PASSWORD",
                "docker.io/pgvector/pgvector:pg17"
            ]
        );
        assert!(!run_args().iter().any(|a| a.contains('=')), "no value on the command line");
    }

    #[test]
    fn start_starts_the_sensei_container() {
        assert_eq!(start_args(), ["start", "sensei-pg"]);
    }
}
