//! A connection whose server vanished mid-statement must give its pool slot
//! back once its caller gives up (#35).
//!
//! After a Windows host sleeps, the Podman VM behind `sensei-pg` is gone but its
//! port forward keeps the daemon's sockets open: in-flight statements wait for
//! an answer that never comes. A caller can cancel its wait (a request timeout),
//! but sqlx then pings the connection before returning it to the pool — with no
//! bound — so the ping waits forever too and the slot is never freed. With
//! every slot held that way, the pool serves nothing until a restart.

use super::super::PgStore;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A TCP proxy to Postgres that can strand its connections: after
/// [`freeze`](Self::freeze), every connection open at that moment forwards
/// nothing more, in either direction, and stays open — a server that vanished
/// behind a forward still holding the socket. Connections made after it work,
/// unless the proxy was [`silence`](Self::silence)d: then new connections are
/// accepted and never answered.
struct StrandingProxy {
    port: u16,
    epoch: Arc<AtomicU64>,
    silent: Arc<AtomicBool>,
}

impl StrandingProxy {
    async fn to(upstream: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let epoch = Arc::new(AtomicU64::new(0));
        let shared = epoch.clone();
        let silent = Arc::new(AtomicBool::new(false));
        let hushed = silent.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                if hushed.load(Ordering::SeqCst) {
                    tokio::spawn(async move {
                        let _held = client;
                        std::future::pending::<()>().await
                    });
                    continue;
                }
                let Ok(server) = TcpStream::connect(&upstream).await else { continue };
                let mine = shared.load(Ordering::SeqCst);
                let (cr, cw) = client.into_split();
                let (sr, sw) = server.into_split();
                tokio::spawn(pump(cr, sw, shared.clone(), mine));
                tokio::spawn(pump(sr, cw, shared.clone(), mine));
            }
        });
        Self { port, epoch, silent }
    }

    fn freeze(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn silence(&self) {
        self.silent.store(true, Ordering::SeqCst);
    }
}

/// Forward one direction until either side closes — or, once the proxy froze
/// after this connection opened, swallow what arrives and hold both halves open
/// forever.
async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    epoch: Arc<AtomicU64>,
    mine: u64,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if epoch.load(Ordering::SeqCst) != mine {
            let _held = (from, to);
            return std::future::pending().await;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

/// `url` with its host and port pointed at `127.0.0.1:<port>`, and the
/// upstream `host:port` it pointed at.
fn through(url: &str, port: u16) -> (String, String) {
    use std::str::FromStr;
    let opts = sqlx_postgres::PgConnectOptions::from_str(url).unwrap();
    let upstream = format!("{}:{}", opts.get_host(), opts.get_port());
    assert!(url.contains(&upstream), "the test URL names its host and port: {url}");
    (url.replacen(&upstream, &format!("127.0.0.1:{port}"), 1), upstream)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_statement_stranded_mid_flight_gives_its_slot_back_once_abandoned() {
    let url = super::super::test_db::url().await.expect("the test database");
    let (_, upstream) = through(&url, 0);
    let proxy = StrandingProxy::to(upstream).await;
    let (proxied, _) = through(&url, proxy.port);
    // Two slots, both taken by the statements about to be stranded.
    let store = PgStore::connect_with(&proxied, 0, 2).await.expect("connect through the proxy");

    let sleep = || async {
        sqlx_core::query::query("SELECT pg_sleep(2)").execute(store.pool()).await.map(|_| ())
    };
    let stranded = async {
        tokio::join!(
            tokio::time::timeout(Duration::from_secs(3), sleep()),
            tokio::time::timeout(Duration::from_secs(3), sleep()),
        )
    };
    let freeze = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        proxy.freeze();
    };
    let ((a, b), ()) = tokio::join!(stranded, freeze);
    // Both waits were abandoned mid-statement: the answers never came.
    assert!(a.is_err() && b.is_err(), "the stranded statements never answer: {a:?} {b:?}");

    // The server is reachable again for new connections. The pool must serve
    // within its acquire timeout — the stranded slots given back — rather than
    // time out because both are still held by a release that never ends.
    let started = std::time::Instant::now();
    let after =
        sqlx_core::query_scalar::query_scalar::<_, i32>("SELECT 1").fetch_one(store.pool()).await;
    assert_eq!(
        after.as_ref().ok(),
        Some(&1),
        "the pool serves again after {:?}: {after:?}",
        started.elapsed()
    );
}

/// The server's start time, asked on a FRESH connection: the probe a scheduled
/// pass uses to learn that the database restarted under it (#35), so it must
/// answer even when every pool slot is held by a stranded statement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_start_time_is_read_without_a_pool_slot() {
    let url = super::super::test_db::url().await.expect("the test database");
    let store = PgStore::connect_with(&url, 0, 1).await.expect("connect");
    // The only slot is taken for the whole probe.
    let _held = store.pool().acquire().await.expect("the one slot");

    assert_eq!(store.last_server_start(), None, "nothing probed yet");
    let started = store
        .server_started_at(Duration::from_secs(5))
        .await
        .expect("the probe does not wait for the pool");
    assert!(started < chrono::Utc::now(), "the server started in the past: {started}");
    let again = store.server_started_at(Duration::from_secs(5)).await.expect("a second probe");
    assert_eq!(started, again, "an unrestarted server reports one start time");
    // Remembered for every clone of the store: the baseline a pass starts from
    // when its own first probe fails.
    assert_eq!(store.clone().last_server_start(), Some(started));
}

/// A server that accepts the connection and then says nothing — the forward
/// left behind by a vanished VM — fails the probe within its bound instead of
/// hanging the pass that asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_server_fails_the_start_time_probe_within_its_bound() {
    let url = super::super::test_db::url().await.expect("the test database");
    let (_, upstream) = through(&url, 0);
    let proxy = StrandingProxy::to(upstream).await;
    let (proxied, _) = through(&url, proxy.port);
    let store = PgStore::connect_with(&proxied, 0, 1).await.expect("connect through the proxy");
    proxy.silence();

    let started = std::time::Instant::now();
    let probe = store.server_started_at(Duration::from_secs(1)).await;
    assert!(probe.is_err(), "a silent server has no start time to give: {probe:?}");
    assert!(started.elapsed() < Duration::from_secs(3), "bounded, took {:?}", started.elapsed());
}

/// #35 residual: an in-flight statement on a half-open socket (host slept,
/// VM gone, forward holding the socket) must be aborted by the server-side
/// bound, not wait forever. Every pooled connection carries the pool-wide
/// statement_timeout from after_connect; jobs needing longer SET LOCAL.
#[tokio::test]
async fn pooled_connections_carry_the_default_statement_timeout() {
    let s = super::super::PgStore::connect_test().await.expect("test store");
    let shown: String = sqlx_core::query_scalar::query_scalar("SHOW statement_timeout")
        .fetch_one(s.pool())
        .await
        .expect("SHOW");
    assert_eq!(shown, "5min", "pool default statement_timeout bound");
}
