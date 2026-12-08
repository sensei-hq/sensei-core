//! The `sensei-pg` Postgres container on Windows (#505, design D3).
//!
//! On Windows, Postgres is the `pgvector/pgvector:pg17` image in a container
//! named `sensei-pg`, with a named data volume, published on `127.0.0.1` at
//! sensei's Postgres port ([`crate::config::postgres_port`]: 55432 unless
//! `PGPORT` says otherwise, sensei-hq/sensei#2); inside it Postgres keeps
//! [`CONTAINER_PORT`]. The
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
pub fn run_args(port: u16) -> Vec<String> {
    let mut args: Vec<String> =
        ["run", "-d", "--name", CONTAINER, "--restart", "unless-stopped"].map(String::from).into();
    // Loopback only: the database is the daemon's, not the network's.
    args.extend(["-p".into(), format!("127.0.0.1:{port}:{CONTAINER_PORT}")]);
    args.extend(["-v".into(), format!("{VOLUME}:/var/lib/postgresql/data")]);
    args.extend(["-e", "POSTGRES_USER", "-e", "POSTGRES_PASSWORD"].map(String::from));
    args.push(IMAGE.into());
    args
}

/// The port Postgres listens on inside the container, whatever the host port.
pub const CONTAINER_PORT: u16 = 5432;

/// `port` for the container's Postgres port: one `host:port` line per binding.
pub fn port_args() -> Vec<String> {
    vec!["port".into(), CONTAINER.into(), format!("{CONTAINER_PORT}/tcp")]
}

/// Whether `port`'s output is exactly one binding, on `127.0.0.1:<port>`. A
/// container created before sensei-hq/sensei#2 is published on `0.0.0.0:5432`
/// (and `[::]:5432`), and an engine cannot change a container's ports.
pub fn published_as(stdout: &str, port: u16) -> bool {
    let bindings: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    bindings == [format!("127.0.0.1:{port}").as_str()]
}

/// Removes the container; its data volume stays.
pub fn rm_args() -> Vec<String> {
    ["rm", "-f", CONTAINER].map(String::from).into()
}

/// Whether an engine's error says the host port is taken by another program,
/// in Docker's, Podman's or Windows' words ("ports are not available" also
/// covers a port inside a range Windows reserves).
pub fn bind_conflict(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    [
        "port is already allocated",
        "address already in use",
        "only one usage of each socket address",
        "ports are not available",
    ]
    .iter()
    .any(|words| s.contains(words))
}

/// `db_url` as a client tool reaches it: unchanged on the host; on Windows,
/// where the tools run in the container, through the container's own socket.
pub fn tool_url(db_url: &str) -> String {
    if cfg!(windows) { in_container_url(db_url) } else { db_url.to_string() }
}

fn in_container_url(db_url: &str) -> String {
    let rest = db_url.split_once("://").map_or(db_url, |(_, rest)| rest);
    let database = rest.find('/').map_or("", |i| &rest[i + 1..]);
    format!("postgresql:///{database}")
}

/// `restart` rather than `stop` + `start`: one call, and Podman sets up the
/// container's published port again, which a container brought back by the
/// engine's own restart policy can be left without.
pub fn restart_args() -> Vec<String> {
    ["restart", CONTAINER].map(String::from).into()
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

/// What one address of the daemon's database host did when asked to speak
/// Postgres.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// Postgres answered.
    Answers,
    /// The connection failed at once; a client moves on to the next address.
    Refused,
    /// The connection hung, or was taken and then not answered: a client
    /// stops here and waits. The port forward of a container engine can
    /// accept on the host with nothing behind it.
    Silent(String),
}

/// Postgres's `SSLRequest`: length 8, code 80877103. Every Postgres answers
/// it with one byte, `S` or `N`, before any credentials are asked for.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

/// Ask one address whether Postgres is behind it.
pub fn reach(addr: std::net::SocketAddr, timeout: Duration) -> Reach {
    use std::io::{Read, Write};
    let mut stream = match std::net::TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(e) => return connect_failure(addr, e.kind()),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut reply = [0u8; 1];
    match stream.write_all(&SSL_REQUEST).and_then(|()| stream.read_exact(&mut reply)) {
        Ok(()) => ssl_reply(addr, reply[0]),
        Err(e) => Reach::Silent(format!("{addr} took the connection but did not answer ({e})")),
    }
}

/// A connect that timed out hangs a client too; any other failure is
/// immediate, and the client moves on.
fn connect_failure(addr: std::net::SocketAddr, kind: std::io::ErrorKind) -> Reach {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => {
            Reach::Silent(format!("connecting to {addr} timed out"))
        }
        _ => Reach::Refused,
    }
}

fn ssl_reply(addr: std::net::SocketAddr, byte: u8) -> Reach {
    match byte {
        b'S' | b'N' => Reach::Answers,
        other => Reach::Silent(format!("{addr} answered {other:#04x}, which is not Postgres")),
    }
}

/// Whether a client connecting to `host:port` reaches Postgres. A client
/// tries the host's addresses in order: a refusal sends it to the next, a
/// silent address stops it there. So the first address that is not refused
/// decides.
pub fn reachable(host: &str, port: u16, timeout: Duration) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<_> =
        (host, port).to_socket_addrs().map_err(|e| format!("{host}: {e}"))?.collect();
    first_decisive(host, port, addrs.into_iter().map(|a| reach(a, timeout)))
}

fn first_decisive(
    host: &str,
    port: u16,
    reaches: impl Iterator<Item = Reach>,
) -> Result<(), String> {
    for r in reaches {
        match r {
            Reach::Answers => return Ok(()),
            Reach::Silent(why) => return Err(why),
            Reach::Refused => {}
        }
    }
    Err(format!("nothing accepts connections on {host}:{port}"))
}

/// Postgres reachable where the daemon looks for it.
pub fn reachable_from_host() -> Result<(), String> {
    let port = crate::config::postgres_port()?;
    reachable(crate::config::POSTGRES_HOST, port, Duration::from_secs(3))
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

    fn addr() -> std::net::SocketAddr {
        "127.0.0.1:5432".parse().unwrap()
    }

    #[test]
    fn postgres_answers_the_ssl_request_with_s_or_n() {
        assert_eq!(ssl_reply(addr(), b'S'), Reach::Answers);
        assert_eq!(ssl_reply(addr(), b'N'), Reach::Answers);
        assert!(matches!(ssl_reply(addr(), b'H'), Reach::Silent(_)));
    }

    #[test]
    fn a_refused_address_passes_the_client_to_the_next() {
        let r = first_decisive("localhost", 5432, [Reach::Refused, Reach::Answers].into_iter());
        assert_eq!(r, Ok(()));
    }

    #[test]
    fn a_silent_address_stops_the_client_even_when_a_later_one_answers() {
        let r = first_decisive(
            "localhost",
            5432,
            [Reach::Silent("::1 hung".into()), Reach::Answers].into_iter(),
        );
        assert_eq!(r, Err("::1 hung".into()));
    }

    #[test]
    fn with_every_address_refused_nothing_accepts() {
        let r = first_decisive("localhost", 5432, [Reach::Refused, Reach::Refused].into_iter());
        assert_eq!(r, Err("nothing accepts connections on localhost:5432".into()));
    }

    #[test]
    fn a_listener_that_takes_the_connection_and_says_nothing_is_silent() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let hold = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(500));
            drop(s);
        });
        assert!(matches!(reach(at, Duration::from_millis(200)), Reach::Silent(_)));
        hold.join().unwrap();
    }

    #[test]
    fn a_listener_that_answers_like_postgres_answers() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let serve = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 8];
            s.read_exact(&mut req).unwrap();
            assert_eq!(req, SSL_REQUEST);
            s.write_all(b"N").unwrap();
        });
        assert_eq!(reach(at, Duration::from_secs(2)), Reach::Answers);
        serve.join().unwrap();
    }

    #[test]
    fn a_refused_connect_moves_on_and_a_timed_out_one_hangs() {
        use std::io::ErrorKind;
        assert_eq!(connect_failure(addr(), ErrorKind::ConnectionRefused), Reach::Refused);
        assert!(matches!(connect_failure(addr(), ErrorKind::TimedOut), Reach::Silent(_)));
    }

    #[test]
    fn restart_restarts_the_sensei_container() {
        assert_eq!(restart_args(), ["restart", "sensei-pg"]);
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
    fn run_publishes_the_port_on_loopback_only_with_a_named_volume_and_names_the_credentials() {
        assert_eq!(
            run_args(55432),
            [
                "run",
                "-d",
                "--name",
                "sensei-pg",
                "--restart",
                "unless-stopped",
                "-p",
                "127.0.0.1:55432:5432",
                "-v",
                "sensei-pgdata:/var/lib/postgresql/data",
                "-e",
                "POSTGRES_USER",
                "-e",
                "POSTGRES_PASSWORD",
                "docker.io/pgvector/pgvector:pg17"
            ]
        );
        assert!(!run_args(55432).iter().any(|a| a.contains('=')), "no value on the command line");
    }

    #[test]
    fn port_asks_for_the_containers_postgres_port() {
        assert_eq!(port_args(), ["port", "sensei-pg", "5432/tcp"]);
    }

    #[test]
    fn published_as_wants_exactly_loopback_on_the_port() {
        assert!(published_as("127.0.0.1:55432", 55432));
        assert!(published_as("127.0.0.1:55432\n", 55432));
        assert!(!published_as("0.0.0.0:5432\n[::]:5432", 55432), "the old 5432 on every address");
        assert!(!published_as("0.0.0.0:55432", 55432), "the LAN can reach it");
        assert!(!published_as("127.0.0.1:55432\n0.0.0.0:55432", 55432), "also on the LAN");
        assert!(!published_as("127.0.0.1:5432", 55432), "another port");
        assert!(!published_as("", 55432), "not published");
    }

    #[test]
    fn rm_removes_the_container_and_keeps_its_volume() {
        assert_eq!(rm_args(), ["rm", "-f", "sensei-pg"]);
    }

    #[test]
    fn a_taken_port_is_recognised_in_each_engines_words() {
        for stderr in [
            "Bind for 127.0.0.1:55432 failed: port is already allocated",
            "listen tcp 127.0.0.1:55432: bind: address already in use",
            "ports are not available: exposing port TCP 127.0.0.1:55432 -> 0.0.0.0:0: listen tcp 127.0.0.1:55432: bind: Only one usage of each socket address (protocol/network address/port) is normally permitted.",
            "ports are not available: exposing port TCP 127.0.0.1:55432: bind: An attempt was made to access a socket in a way forbidden by its access permissions.",
        ] {
            assert!(bind_conflict(stderr), "{stderr}");
        }
        assert!(!bind_conflict("Unable to find image locally"));
    }

    #[test]
    fn in_the_container_a_tool_reaches_the_database_through_its_socket() {
        assert_eq!(in_container_url("postgresql://127.0.0.1:55432/sensei"), "postgresql:///sensei");
        assert_eq!(in_container_url("postgres://127.0.0.1/sensei_e2e"), "postgresql:///sensei_e2e");
        assert_eq!(
            in_container_url("postgresql://127.0.0.1:55432/sensei?sslmode=disable"),
            "postgresql:///sensei?sslmode=disable"
        );
    }

    #[test]
    fn on_the_host_a_tool_takes_the_url_as_it_is() {
        let url = "postgresql://localhost:5432/sensei";
        if !cfg!(windows) {
            assert_eq!(tool_url(url), url);
        }
    }

    #[test]
    fn start_starts_the_sensei_container() {
        assert_eq!(start_args(), ["start", "sensei-pg"]);
    }
}
