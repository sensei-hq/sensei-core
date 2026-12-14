# Design: instance-daemon-port

## Root cause (verified by reading `crates/foundation/src/config.rs`, 2026-12-10)

```rust
Self { daemon_port: DAEMON_PORT, db_name, dir_suffix }
```

`from_env()` derives DB + data dir from `SENSEI_INSTANCE` but hardcodes the port, and the header documents "The daemon port is NOT affected — only one instance can run at a time". Every consumer that needs the port reads it through the config (`daemon_url()` formats `127.0.0.1:{daemon_port}`; the health port-checks call `SenseiConfig::from_env().daemon_port`), so deriving the port in `from_env()` moves the daemon, the app, and the checkers together. Constants that name 7744 directly (`DAEMON_PORT` for the `SENSEI_DAEMON_URL` default in `resolve_daemon_url`) deliberately stay prod-default — instance clients set the URL explicitly.

## Derivation (decided — no fork left open)

```rust
pub fn daemon_port_for_instance(name: Option<&str>) -> u16 {
    match name {
        None | Some("") => DAEMON_PORT,            // 7744 (empty = no instance, belt over from_env's filter)
        Some("e2e") => 7746,   // 7745 is relayd's (`~/.relay/config.toml`) — verified collision, not a guess
        Some(other) => 18000 + (fnv1a_64(other.as_bytes()) % 900) as u16,   // 18000..18899
    }
}

/// FNV-1a, 64-bit, hand-rolled (no fnv dependency in sensei-foundation):
/// offset basis 14695981039346656037, prime 1099511628211, wrapping.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in bytes { h ^= u64::from(*b); h = h.wrapping_mul(1099511628211); }
    h
}
```

Byte-exact matching: `"E2E"` or `" e2e"` hash as unknown names (deterministic, some derived port). `Some("")` is treated as no instance. Unknown-name port collisions (two distinct names hashing into the same of the 900 ports) are a known non-goal — only one named instance runs at a time.

The only instance the e2e-cold setup uses is literally `e2e` (globalSetup-cold reuses the same name, so it never collides with itself). GlobalSetup-inspect deliberately sets NO instance — it resolves the real prod DB by design and is untouched by this change (it does not appear in the table). The e2e row is pinned explicitly because the TS harness must hardcode the same number; unknown names hash deterministically into 18000..18899 via FNV-1a (stable across builds — unlike `DefaultHasher`, which is SipHash with random keys and would make `e2e` itself drift between processes).

Rejected: hash-first for all names (e2e's port would be an unreadable magic number on both sides), and one fixed offset for all named instances (two named instances would collide).

## `from_env()` edit

```rust
Self { daemon_port: daemon_port_for_instance(instance.as_deref()), db_name, dir_suffix }
```

One line. The doc header's "port is NOT affected" sentence is replaced with the isolation rule: instance = DB + data dir + derived port; no instance = 7744. Also update the two comments that describe "only one instance can run at a time" if any.

## Tests (red first)

Unit tests in `config.rs` (same module as the existing `config_instance_override_and_defaults`): None → 7744; e2e → 7746; unknown name → deterministic, within 18000..18899, and never 7744; two runs of the same name agree. Env-mutating assertions join the existing COMBINED test (`config_instance_override_and_defaults` mutates env inline; `sensei-foundation` has no `serial_test` dependency and no `#[serial]` idiom, so separate env-mutating tests would race it — all new env reads go in the combined test).

## Non-goals

- No change to `DAEMON_PORT`, `resolve_daemon_url`, or the client-side URL defaults.
- No CLI flag for the port (the instance derivation is the mechanism; the harness needs no new CLI surface).
- No change to `senseid_binary()` or service management.
