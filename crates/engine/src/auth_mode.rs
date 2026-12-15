//! Assistant auth modes: which credential flow a surface uses —
//! `api_key` (pay-as-you-go) or `subscription` — and the transitions
//! between them. See `openspec/changes/assistant-auth-modes/`.
//!
//! Current config is the runtime source of truth (`gateway.routers.
//! authentication_type` for routers, the `assistants.auth_modes`
//! config key for CLI assistants); committed transitions append to
//! `sensei.assistant_auth_transitions` in the same transaction.

use std::collections::HashMap;

use sensei_store::pg_store::{AUTH_MODES_CONFIG_KEY, PgStore};
use serde::{Deserialize, Serialize};

/// One credential flow: `api_key` (pay-as-you-go) or `subscription`
/// (the provider's subscription login/bearer credential). `none` is a
/// DB-only value for local routers and deliberately has no variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    ApiKey,
    Subscription,
}

impl AuthMode {
    /// Parse a `sensei.auth_type` database value; `None` and anything
    /// unrecognized have no credential kind.
    pub fn parse_db(value: &str) -> Option<Self> {
        match value {
            "api_key" => Some(Self::ApiKey),
            "subscription" => Some(Self::Subscription),
            _ => None,
        }
    }

    /// The `sensei.auth_type` database value.
    pub fn as_db(&self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::Subscription => "subscription",
        }
    }

    /// The keychain account naming this kind's slot.
    pub fn account(&self) -> &'static str {
        self.as_db()
    }
}

/// A surface whose mode can transition: a gateway router (by name) or a
/// CLI assistant (by trait id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSurface {
    Router(String),
    Assistant(String),
}

impl AuthSurface {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Router(_) => "router",
            Self::Assistant(_) => "assistant",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Router(name) => name,
            Self::Assistant(id) => id,
        }
    }
}

/// The pure decision behind a transition: commit, no-op, or refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionDecision {
    Commit { from: AuthMode, to: AuthMode },
    NoOp,
    Refuse(String),
}

/// Decide a transition before anything is written. Same-mode is always
/// a no-op (even unresolved: nothing would change). A real change whose
/// target credential does not resolve refuses — the current mode and
/// the history both stay untouched.
pub fn decide_transition(
    current: AuthMode,
    target: AuthMode,
    target_resolvable: bool,
) -> TransitionDecision {
    if current == target {
        return TransitionDecision::NoOp;
    }
    if !target_resolvable {
        return TransitionDecision::Refuse(format!(
            "target {} credential does not resolve — set it first, then transition",
            target.as_db()
        ));
    }
    TransitionDecision::Commit { from: current, to: target }
}

/// Parse the `assistants.auth_modes` config value (assistant id → mode).
/// Absent, malformed, or unrecognized entries yield no mode — callers
/// default those to `api_key`, today's behavior everywhere.
pub fn parse_auth_modes(raw: Option<&str>) -> HashMap<String, AuthMode> {
    let Some(raw) = raw else { return HashMap::new() };
    let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw) else {
        return HashMap::new();
    };
    map.iter()
        .filter_map(|(id, v)| v.as_str().and_then(AuthMode::parse_db).map(|m| (id.clone(), m)))
        .collect()
}

/// The configured mode for an assistant id; unset means `api_key`.
pub fn mode_for(modes: &HashMap<String, AuthMode>, assistant_id: &str) -> AuthMode {
    modes.get(assistant_id).copied().unwrap_or(AuthMode::ApiKey)
}

/// The mode a recorded family surface reads as, for cost reporting:
/// usage is recorded by family (`activity.sessions.acp_id`, e.g.
/// `claude`) while modes configure per trait id (`claude-code`).
/// Explicit member modes decide — unset members abstain; explicitly
/// split members conflict and read as the default `api_key`, never a
/// guess.
pub fn family_mode(modes: &HashMap<String, AuthMode>, member_ids: &[String]) -> AuthMode {
    let mut explicit = member_ids.iter().filter_map(|id| modes.get(id).copied());
    match explicit.next() {
        None => AuthMode::ApiKey,
        Some(first) if explicit.all(|m| m == first) => first,
        Some(_) => AuthMode::ApiKey,
    }
}

/// What a transition call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionOutcome {
    Committed { from: AuthMode, to: AuthMode, transition_id: uuid::Uuid, created_at: String },
    NoOp { current: AuthMode },
    Refused(String),
}

/// Transition a surface's auth mode: read current config, decide, and
/// (on commit) flip config + append history in one store transaction.
/// `target_resolvable` is the caller's verdict that the TARGET kind's
/// credential/login actually resolves (keychain/env reads are blocking
/// and stay at the daemon edge); a refusal writes nothing.
pub async fn transition_auth_mode(
    pg: &PgStore,
    surface: &AuthSurface,
    target: AuthMode,
    actor: &str,
    reason: Option<&str>,
    target_resolvable: bool,
) -> Result<TransitionOutcome, String> {
    let current = match surface {
        AuthSurface::Router(name) => match pg.router_auth_type(name).await? {
            None => {
                return Ok(TransitionOutcome::Refused(format!("unknown router {name}")));
            }
            Some(db) => match AuthMode::parse_db(&db) {
                Some(mode) => mode,
                None => {
                    return Ok(TransitionOutcome::Refused(format!(
                        "router {name} is local (authentication_type none) \
                         and has no credential kind to transition"
                    )));
                }
            },
        },
        AuthSurface::Assistant(id) => {
            let raw = pg.get_config(AUTH_MODES_CONFIG_KEY).await?;
            mode_for(&parse_auth_modes(raw.as_deref()), id)
        }
    };
    match decide_transition(current, target, target_resolvable) {
        TransitionDecision::NoOp => Ok(TransitionOutcome::NoOp { current }),
        TransitionDecision::Refuse(why) => Ok(TransitionOutcome::Refused(why)),
        TransitionDecision::Commit { from, to } => {
            let row = pg
                .apply_auth_transition(sensei_store::pg_store::AuthTransitionWrite {
                    surface_kind: surface.kind_str(),
                    surface_id: surface.id(),
                    from_mode: from.as_db(),
                    to_mode: to.as_db(),
                    actor,
                    reason,
                })
                .await?;
            Ok(TransitionOutcome::Committed {
                from,
                to,
                transition_id: row.id,
                created_at: row.created_at,
            })
        }
    }
}

/// One environment edit a spawn must make for the child to bill the
/// configured credential kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvEdit {
    Set(String, String),
    Remove(String),
}

impl EnvEdit {
    /// Apply this edit to a child process about to spawn.
    pub fn apply(&self, cmd: &mut std::process::Command) {
        match self {
            Self::Set(name, value) => {
                cmd.env(name, value);
            }
            Self::Remove(name) => {
                cmd.env_remove(name);
            }
        }
    }
}

/// The spawn environment for one assistant process, as a pure function
/// of (provider API-key variables, configured mode, resolved
/// credential): `subscription` removes the provider variables so the
/// CLI's own login applies — a resolved credential never leaks in;
/// `api_key` sets the primary variable from the resolved credential,
/// and a missing/blank credential refuses BEFORE any process starts,
/// naming the remedy. An adapter declaring no variables (file-based
/// credential, e.g. muse) is unaffected in either mode. Mode is
/// authoritative: no silent fallback across kinds.
pub fn spawn_env_edits(
    vars: &[&str],
    mode: AuthMode,
    credential: Option<&str>,
) -> Result<Vec<EnvEdit>, String> {
    match mode {
        AuthMode::Subscription => {
            Ok(vars.iter().map(|v| EnvEdit::Remove((*v).to_string())).collect())
        }
        AuthMode::ApiKey => {
            let Some(primary) = vars.first() else { return Ok(Vec::new()) };
            match credential.map(str::trim).filter(|k| !k.is_empty()) {
                Some(key) => Ok(vec![EnvEdit::Set(primary.to_string(), key.to_string())]),
                None => Err(format!(
                    "no api_key credential resolves for {primary} — set {primary} or store \
                     the key for this router, then retry"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_store::pg_store::PgStore;

    // ── Spawn environment (openspec assistant-auth-modes) ──────────

    #[test]
    fn subscription_spawn_strips_provider_key_vars() {
        let edits =
            spawn_env_edits(&["ANTHROPIC_API_KEY"], AuthMode::Subscription, Some("sk-live"))
                .unwrap();
        assert_eq!(edits, vec![EnvEdit::Remove("ANTHROPIC_API_KEY".to_string())]);
        // A resolved credential never leaks into a subscription spawn:
        // no silent fallback across kinds in either direction.
        let edits = spawn_env_edits(&["ANTHROPIC_API_KEY"], AuthMode::Subscription, None).unwrap();
        assert_eq!(edits, vec![EnvEdit::Remove("ANTHROPIC_API_KEY".to_string())]);
    }

    #[test]
    fn api_key_spawn_injects_resolved_key_under_primary_var() {
        let edits =
            spawn_env_edits(&["ANTHROPIC_API_KEY"], AuthMode::ApiKey, Some("sk-1")).unwrap();
        assert_eq!(edits, vec![EnvEdit::Set("ANTHROPIC_API_KEY".to_string(), "sk-1".to_string())]);
    }

    #[test]
    fn api_key_spawn_without_credential_fails_naming_the_remedy() {
        for missing in [None, Some(""), Some("   ")] {
            let err = spawn_env_edits(&["ANTHROPIC_API_KEY"], AuthMode::ApiKey, missing)
                .expect_err("no credential, no spawn");
            assert!(err.contains("ANTHROPIC_API_KEY"), "remedy names the variable: {err}");
        }
    }

    #[test]
    fn no_surface_adapter_spawn_is_unaffected() {
        // File-based assistants (muse) own their credential file; the
        // spawn env neither strips nor injects for them, either mode.
        assert_eq!(spawn_env_edits(&[], AuthMode::Subscription, None), Ok(vec![]));
        assert_eq!(spawn_env_edits(&[], AuthMode::ApiKey, None), Ok(vec![]));
    }

    #[test]
    fn spawn_env_for_resolves_adapter_vars_and_rejects_unknown() {
        let edits =
            crate::assistants::spawn_env_for("claude-code", AuthMode::Subscription, None).unwrap();
        assert_eq!(edits, vec![EnvEdit::Remove("ANTHROPIC_API_KEY".to_string())]);
        let edits = crate::assistants::spawn_env_for("claude-code", AuthMode::ApiKey, Some("sk-2"))
            .unwrap();
        assert_eq!(edits, vec![EnvEdit::Set("ANTHROPIC_API_KEY".to_string(), "sk-2".to_string())]);
        let err = crate::assistants::spawn_env_for("no-such", AuthMode::ApiKey, Some("sk"))
            .expect_err("unknown assistant has no spawn env");
        assert!(err.contains("no-such"), "{err}");
    }

    #[test]
    fn applying_edits_sets_and_removes_child_env() {
        let mut cmd = std::process::Command::new("true");
        cmd.env("ANTHROPIC_API_KEY", "stale");
        EnvEdit::Remove("ANTHROPIC_API_KEY".to_string()).apply(&mut cmd);
        let envs: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned()))
            })
            .collect();
        assert!(
            envs.iter().any(|(k, v)| k == "ANTHROPIC_API_KEY" && v.is_none()),
            "the stale key is removed for the child: {envs:?}"
        );
        EnvEdit::Set("ANTHROPIC_API_KEY".to_string(), "fresh".to_string()).apply(&mut cmd);
        let envs: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned()))
            })
            .collect();
        assert!(
            envs.iter().any(|(k, v)| k == "ANTHROPIC_API_KEY" && v.as_deref() == Some("fresh")),
            "the resolved key reaches the child: {envs:?}"
        );
    }

    #[test]
    fn family_mode_requires_member_agreement() {
        use std::collections::HashMap;
        let modes: HashMap<String, AuthMode> =
            [("claude-code".to_string(), AuthMode::Subscription)].into_iter().collect();
        // One member: its mode.
        assert_eq!(family_mode(&modes, &["claude-code".to_string()]), AuthMode::Subscription);
        // Unset members abstain: one member's explicit mode is the
        // family's, or the common case (claude-code set, its sibling
        // unset) could never read as subscription.
        assert_eq!(
            family_mode(&modes, &["claude-code".to_string(), "claude-desktop".to_string()]),
            AuthMode::Subscription
        );
        // Explicitly split members conflict — the default kind, never a guess.
        let split_modes: HashMap<String, AuthMode> = [
            ("claude-code".to_string(), AuthMode::Subscription),
            ("claude-desktop".to_string(), AuthMode::ApiKey),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            family_mode(&split_modes, &["claude-code".to_string(), "claude-desktop".to_string()]),
            AuthMode::ApiKey
        );
        // No members: the default.
        assert_eq!(family_mode(&modes, &[]), AuthMode::ApiKey);
        assert_eq!(family_mode(&modes, &["muse".to_string()]), AuthMode::ApiKey);
    }

    #[test]
    fn db_values_parse_and_round_trip() {
        assert_eq!(AuthMode::parse_db("api_key"), Some(AuthMode::ApiKey));
        assert_eq!(AuthMode::parse_db("subscription"), Some(AuthMode::Subscription));
        assert_eq!(AuthMode::parse_db("none"), None);
        assert_eq!(AuthMode::parse_db("garbage"), None);
        assert_eq!(AuthMode::ApiKey.as_db(), "api_key");
        assert_eq!(AuthMode::Subscription.as_db(), "subscription");
        assert_eq!(AuthMode::ApiKey.account(), "api_key");
        assert_eq!(AuthMode::Subscription.account(), "subscription");
    }

    #[test]
    fn decide_transition_covers_commit_noop_and_refusal() {
        assert_eq!(
            decide_transition(AuthMode::ApiKey, AuthMode::Subscription, true),
            TransitionDecision::Commit { from: AuthMode::ApiKey, to: AuthMode::Subscription }
        );
        assert_eq!(
            decide_transition(AuthMode::Subscription, AuthMode::ApiKey, true),
            TransitionDecision::Commit { from: AuthMode::Subscription, to: AuthMode::ApiKey }
        );
        assert_eq!(
            decide_transition(AuthMode::ApiKey, AuthMode::ApiKey, true),
            TransitionDecision::NoOp
        );
        // Same-mode is a no-op even when nothing resolves: nothing changes.
        assert_eq!(
            decide_transition(AuthMode::Subscription, AuthMode::Subscription, false),
            TransitionDecision::NoOp
        );
        match decide_transition(AuthMode::ApiKey, AuthMode::Subscription, false) {
            TransitionDecision::Refuse(why) => {
                assert!(why.contains("subscription"), "refusal names the target kind: {why}");
            }
            other => panic!("expected Refuse, got {other:?}"),
        }
    }

    #[test]
    fn auth_modes_config_parses_and_defaults_to_api_key() {
        let parsed = parse_auth_modes(Some(
            r#"{"claude-code":"subscription","muse":"bogus","codex":"api_key"}"#,
        ));
        assert_eq!(mode_for(&parsed, "claude-code"), AuthMode::Subscription);
        assert_eq!(mode_for(&parsed, "muse"), AuthMode::ApiKey, "bad value ignored");
        assert_eq!(mode_for(&parsed, "codex"), AuthMode::ApiKey);
        assert_eq!(mode_for(&parsed, "unset"), AuthMode::ApiKey, "absent defaults to api_key");
        assert!(parse_auth_modes(None).is_empty());
        assert!(parse_auth_modes(Some("not json")).is_empty());
        assert!(parse_auth_modes(Some("[]")).is_empty());
    }

    async fn seed_router(pg: &PgStore, name: &str) {
        sqlx_core::query::query(
            "INSERT INTO gateway.routers(name, display_name, router_type) VALUES($1, $2, 'direct')",
        )
        .bind(name)
        .bind(name)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn router_transition_commits_config_and_history_both_ways() {
        let pg = PgStore::test_store().await;
        let name = format!("authtest_{}", uuid::Uuid::new_v4());
        seed_router(&pg, &name).await;
        let surface = AuthSurface::Router(name.clone());

        let first = transition_auth_mode(
            &pg,
            &surface,
            AuthMode::Subscription,
            "user",
            Some("switched to subscription"),
            true,
        )
        .await
        .unwrap();
        match first {
            TransitionOutcome::Committed { from, to, .. } => {
                assert_eq!((from, to), (AuthMode::ApiKey, AuthMode::Subscription));
            }
            other => panic!("expected Committed, got {other:?}"),
        }
        assert_eq!(pg.router_auth_type(&name).await.unwrap().as_deref(), Some("subscription"));

        // No-op: same mode again writes no second row.
        let noop = transition_auth_mode(&pg, &surface, AuthMode::Subscription, "user", None, true)
            .await
            .unwrap();
        assert!(matches!(noop, TransitionOutcome::NoOp { .. }), "got {noop:?}");
        let hist = pg.auth_transitions("router", &name, 10).await.unwrap();
        assert_eq!(hist.len(), 1, "same-mode set records nothing");

        // Back to api_key: second row, reverse direction.
        let back = transition_auth_mode(&pg, &surface, AuthMode::ApiKey, "user", None, true)
            .await
            .unwrap();
        assert!(matches!(back, TransitionOutcome::Committed { .. }), "got {back:?}");
        let hist = pg.auth_transitions("router", &name, 10).await.unwrap();
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0].from_mode, "subscription", "latest first");
        assert_eq!(hist[0].to_mode, "api_key");
        assert_eq!(hist[1].from_mode, "api_key");
        assert_eq!(hist[1].reason.as_deref(), Some("switched to subscription"));

        sqlx_core::query::query("DELETE FROM gateway.routers WHERE name = $1")
            .bind(&name)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn refused_transition_changes_nothing_and_writes_no_history() {
        let pg = PgStore::test_store().await;
        let name = format!("authtest_{}", uuid::Uuid::new_v4());
        seed_router(&pg, &name).await;
        let surface = AuthSurface::Router(name.clone());

        let outcome =
            transition_auth_mode(&pg, &surface, AuthMode::Subscription, "user", None, false)
                .await
                .unwrap();
        match outcome {
            TransitionOutcome::Refused(why) => {
                assert!(why.contains("subscription"), "names the target kind: {why}");
            }
            other => panic!("expected Refused, got {other:?}"),
        }
        assert_eq!(pg.router_auth_type(&name).await.unwrap().as_deref(), Some("api_key"));
        assert!(pg.auth_transitions("router", &name, 10).await.unwrap().is_empty());

        sqlx_core::query::query("DELETE FROM gateway.routers WHERE name = $1")
            .bind(&name)
            .execute(pg.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn assistant_transition_merges_into_config_without_clobbering() {
        let pg = PgStore::test_store().await;
        let id = format!("assistant_{}", uuid::Uuid::new_v4());
        let other = format!("assistant_{}", uuid::Uuid::new_v4());
        pg.set_config("assistants.auth_modes", &format!(r#"{{"{other}":"subscription"}}"#))
            .await
            .unwrap();

        let surface = AuthSurface::Assistant(id.clone());
        let outcome =
            transition_auth_mode(&pg, &surface, AuthMode::Subscription, "user", None, true)
                .await
                .unwrap();
        assert!(matches!(outcome, TransitionOutcome::Committed { .. }), "got {outcome:?}");

        let raw = pg.get_config("assistants.auth_modes").await.unwrap().unwrap();
        let modes = parse_auth_modes(Some(&raw));
        assert_eq!(mode_for(&modes, &id), AuthMode::Subscription);
        assert_eq!(mode_for(&modes, &other), AuthMode::Subscription, "sibling mode preserved");

        let hist = pg.auth_transitions("assistant", &id, 10).await.unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].surface_kind, "assistant");

        pg.delete_config("assistants.auth_modes").await.unwrap();
    }

    #[tokio::test]
    async fn transition_on_local_router_is_refused() {
        let pg = PgStore::test_store().await;
        let name = format!("authtest_{}", uuid::Uuid::new_v4());
        sqlx_core::query::query(
            "INSERT INTO gateway.routers(name, display_name, router_type, authentication_type)
             VALUES($1, $2, 'local', 'none')",
        )
        .bind(&name)
        .bind(&name)
        .execute(pg.pool())
        .await
        .unwrap();

        let outcome = transition_auth_mode(
            &pg,
            &AuthSurface::Router(name.clone()),
            AuthMode::Subscription,
            "user",
            None,
            true,
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, TransitionOutcome::Refused(_)),
            "local (none) routers have no credential kind to transition: {outcome:?}"
        );

        sqlx_core::query::query("DELETE FROM gateway.routers WHERE name = $1")
            .bind(&name)
            .execute(pg.pool())
            .await
            .unwrap();
    }
}
