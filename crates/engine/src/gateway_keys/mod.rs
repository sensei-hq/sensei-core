//! OS credential store for every secret the daemon keeps — gateway router API
//! keys, dōjō device tokens, Supabase / GitHub session tokens.
//!
//! Secrets live in the platform store, never Postgres; the database holds only a
//! handle (`credential_ref`). The backend is the `keyring` crate on every OS (see
//! [`keyring_store`]). On macOS the original `/usr/bin/security` backend
//! ([`macos_security`]) remains selectable as a rollback with
//! `SENSEI_CREDENTIAL_BACKEND=security`.
//!
//! Router keys use service `com.sensei.gateway.router.<router_id>`, account
//! `"default"` (one key per router for now; per-workspace overrides would use
//! `account = workspace_id` later).
//!
//! # Headless Linux (decision, core #18, 2026-12-14)
//!
//! Linux needs a running Secret Service (desktop session). Headless — no
//! session bus, no gnome-keyring — reads return `Unavailable`, never a
//! silent miss, so a daemon there simply has no usable credentials until a
//! service runs. Linux artifacts keep shipping for desktop sessions; CI
//! provisions a headless Secret Service so the roundtrips run on Linux too.
//! An encrypted-file fallback was rejected for now: with no OS store there
//! is no anchor to hold the key, so the file would protect little. Revisit
//! if headless-server use materialises.
//!
//! # Blocking
//! Every call talks to the OS store synchronously (a D-Bus round trip, a
//! Keychain call, or a spawned process). Callers in an async context must wrap
//! them in `tokio::task::spawn_blocking`.

mod keyring_store;
#[cfg(target_os = "macos")]
mod macos_security;

use std::sync::OnceLock;

const ACCOUNT: &str = "default";

/// Environment variable that picks the backend. Unset means `keyring`.
const BACKEND_ENV: &str = "SENSEI_CREDENTIAL_BACKEND";

fn service_name(router_id: &str) -> String {
    format!("com.sensei.gateway.router.{router_id}")
}

#[derive(Debug, thiserror::Error)]
pub enum KeychainError {
    #[error("key not found in keychain")]
    NotFound,
    /// The store exists but cannot be used right now — no Secret Service
    /// running, a locked collection, access denied. Distinct from `NotFound` so a
    /// caller never reads "could not look" as "nothing stored".
    #[error("credential store unavailable: {0}")]
    Unavailable(String),
    #[error("credential store error: {0}")]
    Store(String),
    /// The OS refused without asking: this binary is not trusted on the item
    /// and the daemon does not prompt (#283). Approve it from sensei, or sign
    /// local builds with `make dev-signing-cert` so the trust survives a rebuild.
    #[error("keychain access needs approval")]
    NeedsApproval,
    #[error("keychain command failed: {0}")]
    CommandFailed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Keyring,
    #[cfg(target_os = "macos")]
    MacosSecurity,
}

/// Resolve the backend from the env value. Pure, so the choice is testable.
///
/// An unrecognised value is not silently ignored: it is warned about and the
/// default is used, because refusing to start over a rollback switch would turn
/// a typo into a daemon that cannot read any credential.
fn parse_backend(value: Option<&str>) -> Backend {
    match value.map(str::trim) {
        None | Some("") | Some("keyring") => Backend::Keyring,
        #[cfg(target_os = "macos")]
        Some("security") => Backend::MacosSecurity,
        Some(other) => {
            tracing::warn!(
                value = other,
                "{BACKEND_ENV} is not a backend available on this platform; using keyring"
            );
            Backend::Keyring
        }
    }
}

fn backend() -> Backend {
    static BACKEND: OnceLock<Backend> = OnceLock::new();
    *BACKEND.get_or_init(|| parse_backend(std::env::var(BACKEND_ENV).ok().as_deref()))
}

/// Run `f` with keychain prompts allowed on this thread (#283).
///
/// The daemon never prompts by default: a background pass that waits on a
/// dialog nobody is watching stops its worker. Only an action the user just
/// took — signing in or out, saving a router key — may ask.
pub fn allow_prompt<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PROMPT_ALLOWED.set(self.0);
        }
    }
    let _restore = Restore(PROMPT_ALLOWED.replace(true));
    f()
}

thread_local! {
    static PROMPT_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the current thread may prompt — false outside [`allow_prompt`].
///
/// Only the macOS keychain path can prompt, so only it (and the tests) read
/// this; elsewhere it would be dead code, which Linux CI's clippy rejects.
#[cfg(any(target_os = "macos", test))]
pub fn prompting_allowed() -> bool {
    PROMPT_ALLOWED.get()
}

/// Store a secret, replacing any existing value for `(service, account)`.
pub fn keychain_set(service: &str, account: &str, secret: &str) -> Result<(), KeychainError> {
    match backend() {
        Backend::Keyring => keyring_store::set(service, account, secret),
        #[cfg(target_os = "macos")]
        Backend::MacosSecurity => macos_security::set(service, account, secret),
    }
}

/// Read a secret. `NotFound` only when nothing is stored; a store that cannot be
/// reached is an error of its own.
pub fn keychain_get(service: &str, account: &str) -> Result<String, KeychainError> {
    match backend() {
        Backend::Keyring => keyring_store::get(service, account),
        #[cfg(target_os = "macos")]
        Backend::MacosSecurity => macos_security::get(service, account),
    }
}

/// Remove a secret. A missing entry is success.
pub fn keychain_delete(service: &str, account: &str) -> Result<(), KeychainError> {
    match backend() {
        Backend::Keyring => keyring_store::delete(service, account),
        #[cfg(target_os = "macos")]
        Backend::MacosSecurity => macos_security::delete(service, account),
    }
}

pub fn set_key(router_id: &str, key: &str) -> Result<(), KeychainError> {
    keychain_set(&service_name(router_id), ACCOUNT, key)
}

/// Read a router key. Returns NotFound if absent.
pub fn get_key(router_id: &str) -> Result<String, KeychainError> {
    keychain_get(&service_name(router_id), ACCOUNT)
}

/// Delete a router key. Returns Ok(()) whether or not it existed.
pub fn delete_key(router_id: &str) -> Result<(), KeychainError> {
    keychain_delete(&service_name(router_id), ACCOUNT)
}

/// Store a router credential in its kind's slot (`api_key` / `subscription`
/// accounts). The legacy `"default"` account is never written here.
pub fn set_key_for_mode(
    router_id: &str,
    mode: crate::auth_mode::AuthMode,
    key: &str,
) -> Result<(), KeychainError> {
    keychain_set(&service_name(router_id), mode.account(), key)
}

/// Read a router credential from its kind's slot. The `api_key` kind falls
/// back to the legacy `"default"` account so keychains written before kind
/// slots existed keep resolving with no migration.
pub fn get_key_for_mode(
    router_id: &str,
    mode: crate::auth_mode::AuthMode,
) -> Result<String, KeychainError> {
    use crate::auth_mode::AuthMode;

    match keychain_get(&service_name(router_id), mode.account()) {
        Ok(key) => Ok(key),
        Err(KeychainError::NotFound) if mode == AuthMode::ApiKey => get_key(router_id),
        Err(e) => Err(e),
    }
}

/// Delete a router credential's kind slot. Deleting the `api_key` kind
/// also clears the legacy `"default"` account, or the fallback read in
/// [`get_key_for_mode`] would resurrect the deleted key.
pub fn delete_key_for_mode(
    router_id: &str,
    mode: crate::auth_mode::AuthMode,
) -> Result<(), KeychainError> {
    use crate::auth_mode::AuthMode;

    keychain_delete(&service_name(router_id), mode.account())?;
    if mode == AuthMode::ApiKey {
        delete_key(router_id)?;
    }
    Ok(())
}

/// What the store says about one router's key (#285). Three answers, because
/// "could not read it" is not "not set": a key the Keychain withholds after a
/// rebuild would otherwise read as a router nobody configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStanding {
    Set(String),
    NotSet,
    Unreadable(String),
}

/// The standing a read comes to. Pure, so each case is testable.
pub fn standing_of(read: Result<String, KeychainError>) -> KeyStanding {
    match read {
        Ok(key) => KeyStanding::Set(key),
        Err(KeychainError::NotFound) => KeyStanding::NotSet,
        Err(e) => KeyStanding::Unreadable(e.to_string()),
    }
}

/// A router's key, read quietly.
pub fn key_standing(router_id: &str) -> KeyStanding {
    standing_of(get_key(router_id))
}

/// One kind slot's standing, read quietly (legacy fallback included for
/// the `api_key` kind, as in [`get_key_for_mode`]).
pub fn key_standing_for_mode(router_id: &str, mode: crate::auth_mode::AuthMode) -> KeyStanding {
    standing_of(get_key_for_mode(router_id, mode))
}

/// What a roundtrip test should do about the store it is about to use (#18).
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Run,
    Skip,
}

/// Classify a probe read. The store answered (a value, or a clean miss) ⇒
/// run. Only `Unavailable` — no store reachable — may skip, and never when
/// the environment requires a service (CI), where a skip would pass
/// vacuously while the Linux path stayed untested.
#[cfg(test)]
fn probe_outcome(
    read: &Result<String, KeychainError>,
    require: bool,
) -> Result<ProbeOutcome, String> {
    match read {
        Ok(_) | Err(KeychainError::NotFound) => Ok(ProbeOutcome::Run),
        Err(KeychainError::Unavailable(why)) if require => Err(format!(
            "SENSEI_REQUIRE_SECRET_SERVICE set but no credential store is reachable: {why}"
        )),
        Err(KeychainError::Unavailable(_)) => Ok(ProbeOutcome::Skip),
        Err(_) => Ok(ProbeOutcome::Run),
    }
}

/// Probe the real store once: `true` means run the roundtrip, `false` means
/// skip (headless, not required). A required-but-absent store panics.
#[cfg(test)]
fn roundtrip_or_skip(test_name: &str) -> bool {
    let require = matches!(std::env::var("SENSEI_REQUIRE_SECRET_SERVICE").as_deref(), Ok("1"));
    let probe = keychain_get("com.sensei.gateway.router.test-probe", ACCOUNT);
    match probe_outcome(&probe, require) {
        Ok(ProbeOutcome::Run) => true,
        Ok(ProbeOutcome::Skip) => {
            eprintln!("{test_name}: skipping — no credential store reachable (headless)");
            false
        }
        Err(why) => panic!("{test_name}: {why}"),
    }
}

impl KeyStanding {
    /// The key to hand the gateway, if there is one. An unreadable key is
    /// logged with its reason, since the gateway can only take a key or none.
    pub fn usable(self, router_id: &str) -> Option<String> {
        match self {
            Self::Set(key) => Some(key),
            Self::NotSet => None,
            Self::Unreadable(why) => {
                tracing::warn!(router_id, error = %why, "router key is set but unreadable");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_id() -> String {
        format!("test-{}", uuid::Uuid::new_v4())
    }

    #[test]
    fn roundtrip_set_get_delete() {
        if !roundtrip_or_skip("roundtrip_set_get_delete") {
            return;
        }
        let id = unique_id();
        assert_eq!(key_standing(&id), KeyStanding::NotSet, "fresh id should not have a key");

        set_key(&id, "sk-test-12345").expect("set should succeed");
        let key = get_key(&id).expect("get should succeed");
        assert_eq!(key, "sk-test-12345");
        assert_eq!(key_standing(&id), KeyStanding::Set("sk-test-12345".into()));

        delete_key(&id).expect("delete should succeed");
        assert_eq!(key_standing(&id), KeyStanding::NotSet, "not set after delete");
        assert!(matches!(get_key(&id), Err(KeychainError::NotFound)));
    }

    #[test]
    fn set_replaces_existing_value() {
        if !roundtrip_or_skip("set_replaces_existing_value") {
            return;
        }
        let id = unique_id();
        set_key(&id, "first").unwrap();
        set_key(&id, "second").unwrap();
        assert_eq!(get_key(&id).unwrap(), "second");
        delete_key(&id).unwrap();
    }

    #[test]
    fn delete_missing_is_noop() {
        if !roundtrip_or_skip("delete_missing_is_noop") {
            return;
        }
        let id = unique_id();
        delete_key(&id).expect("delete on missing should not error");
    }

    /// #283: quiet unless the caller says the user is there to answer.
    #[test]
    fn prompting_is_allowed_only_inside_allow_prompt() {
        assert!(!prompting_allowed());
        assert!(allow_prompt(prompting_allowed));
        assert!(!prompting_allowed(), "the scope ends with the call");
        let other = std::thread::spawn(|| {
            allow_prompt(|| std::thread::spawn(prompting_allowed).join().unwrap())
        });
        assert!(!other.join().unwrap(), "another thread is not in the scope");
    }

    /// #285: a key the store would not hand over is unreadable, not unset.
    #[test]
    fn a_withheld_key_is_unreadable_not_unset() {
        assert_eq!(standing_of(Ok("sk".into())), KeyStanding::Set("sk".into()));
        assert_eq!(standing_of(Err(KeychainError::NotFound)), KeyStanding::NotSet);
        assert_eq!(
            standing_of(Err(KeychainError::NeedsApproval)),
            KeyStanding::Unreadable("keychain access needs approval".into())
        );
        assert_eq!(KeyStanding::Set("sk".into()).usable("openai"), Some("sk".into()));
        assert_eq!(KeyStanding::NotSet.usable("openai"), None);
        assert_eq!(KeyStanding::Unreadable("x".into()).usable("openai"), None);
    }

    #[test]
    fn service_name_uses_router_id() {
        assert_eq!(service_name("openai"), "com.sensei.gateway.router.openai");
    }

    #[test]
    fn keyring_is_the_default_backend() {
        assert_eq!(parse_backend(None), Backend::Keyring);
        assert_eq!(parse_backend(Some("")), Backend::Keyring);
        assert_eq!(parse_backend(Some("keyring")), Backend::Keyring);
    }

    #[test]
    fn an_unknown_backend_falls_back_to_keyring() {
        assert_eq!(parse_backend(Some("bogus")), Backend::Keyring);
    }

    // #18: on Linux the roundtrip tests run wherever a Secret Service is
    // reachable and skip where none is (headless) — unless the environment
    // requires one (CI), where an absent service must fail, never pass
    // vacuously.
    #[test]
    fn probe_runs_when_the_store_answers() {
        assert_eq!(probe_outcome(&Ok("x".to_string()), false), Ok(ProbeOutcome::Run));
        assert_eq!(
            probe_outcome(&Err(KeychainError::NotFound), false),
            Ok(ProbeOutcome::Run),
            "a missing entry proves the store answered"
        );
        assert_eq!(probe_outcome(&Err(KeychainError::NotFound), true), Ok(ProbeOutcome::Run));
    }

    #[test]
    fn probe_skips_when_no_store_is_reachable() {
        let down = Err(KeychainError::Unavailable("no Secret Service".into()));
        assert_eq!(probe_outcome(&down, false), Ok(ProbeOutcome::Skip));
        assert!(probe_outcome(&down, true).is_err(), "required + unavailable must fail, not skip");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn security_selects_the_legacy_macos_backend() {
        assert_eq!(parse_backend(Some("security")), Backend::MacosSecurity);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn security_is_not_a_backend_off_macos() {
        assert_eq!(parse_backend(Some("security")), Backend::Keyring);
    }

    #[test]
    fn kind_slots_are_isolated_and_legacy_default_reads_as_api_key() {
        use crate::auth_mode::AuthMode;

        if !roundtrip_or_skip("kind_slots_are_isolated_and_legacy_default_reads_as_api_key") {
            return;
        }
        let id = unique_id();
        // Legacy slot (written by set_key) reads back as the api_key kind.
        set_key(&id, "legacy-key").unwrap();
        assert_eq!(get_key_for_mode(&id, AuthMode::ApiKey).unwrap(), "legacy-key");
        assert_eq!(
            key_standing_for_mode(&id, AuthMode::ApiKey),
            KeyStanding::Set("legacy-key".to_string())
        );

        // The subscription slot is separate: writing it must not disturb
        // the api_key slot, and deleting one kind leaves the other.
        set_key_for_mode(&id, AuthMode::Subscription, "sub-token").unwrap();
        assert_eq!(get_key_for_mode(&id, AuthMode::Subscription).unwrap(), "sub-token");
        assert_eq!(get_key_for_mode(&id, AuthMode::ApiKey).unwrap(), "legacy-key");

        delete_key_for_mode(&id, AuthMode::ApiKey).unwrap();
        assert_eq!(get_key_for_mode(&id, AuthMode::Subscription).unwrap(), "sub-token");
        assert!(matches!(key_standing_for_mode(&id, AuthMode::ApiKey), KeyStanding::NotSet));

        delete_key_for_mode(&id, AuthMode::Subscription).unwrap();
        delete_key(&id).unwrap();
    }
}
