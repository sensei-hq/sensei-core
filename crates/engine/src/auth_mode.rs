//! Assistant auth modes: which credential flow a surface uses —
//! `api_key` (pay-as-you-go) or `subscription` — and the transitions
//! between them. See `openspec/changes/assistant-auth-modes/`.
//!
//! Current config is the runtime source of truth (`gateway.routers.
//! authentication_type` for routers, the `assistants.auth_modes`
//! config key for CLI assistants); committed transitions append to
//! `sensei.assistant_auth_transitions` in the same transaction.

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_store::pg_store::PgStore;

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
