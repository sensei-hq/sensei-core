use super::*;

// ── Assistant auth transitions (openspec assistant-auth-modes) ──────

async fn seed_router(s: &PgStore, name: &str) {
    sqlx_core::query::query(
        "INSERT INTO gateway.routers(name, display_name, router_type) VALUES($1, $2, 'direct')",
    )
    .bind(name)
    .bind(name)
    .execute(s.pool())
    .await
    .unwrap();
}

async fn drop_router(s: &PgStore, name: &str) {
    sqlx_core::query::query("DELETE FROM gateway.routers WHERE name = $1")
        .bind(name)
        .execute(s.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn apply_router_transition_flips_column_and_appends_history() {
    let s = PgStore::test_store().await;
    let name = format!("authtrans_{}", uuid::Uuid::new_v4());
    seed_router(&s, &name).await;

    let row = s
        .apply_auth_transition(AuthTransitionWrite {
            surface_kind: "router",
            surface_id: &name,
            from_mode: "api_key",
            to_mode: "subscription",
            actor: "user",
            reason: Some("switched to subscription"),
        })
        .await
        .unwrap();
    assert_eq!(row.from_mode, "api_key");
    assert_eq!(row.to_mode, "subscription");
    assert_eq!(row.surface_kind, "router");
    assert_eq!(row.surface_id, name);
    assert_eq!(row.actor, "user");
    assert_eq!(row.reason.as_deref(), Some("switched to subscription"));
    assert_eq!(s.router_auth_type(&name).await.unwrap().as_deref(), Some("subscription"));

    let hist = s.auth_transitions("router", &name, 10).await.unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].id, row.id);
    let latest = s.latest_auth_transition("router", &name).await.unwrap().unwrap();
    assert_eq!(latest.id, row.id);

    drop_router(&s, &name).await;
}

#[tokio::test]
async fn apply_assistant_transition_merges_config_preserving_siblings() {
    let s = PgStore::test_store().await;
    let a = format!("asst_{}", uuid::Uuid::new_v4());
    let b = format!("asst_{}", uuid::Uuid::new_v4());
    s.set_config("assistants.auth_modes", &format!(r#"{{"{b}":"subscription"}}"#)).await.unwrap();

    s.apply_auth_transition(AuthTransitionWrite {
        surface_kind: "assistant",
        surface_id: &a,
        from_mode: "api_key",
        to_mode: "subscription",
        actor: "user",
        reason: None,
    })
    .await
    .unwrap();

    let raw = s.get_config("assistants.auth_modes").await.unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v[&a], "subscription");
    assert_eq!(v[&b], "subscription", "sibling entry preserved");

    let hist = s.auth_transitions("assistant", &a, 10).await.unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].surface_kind, "assistant");

    s.delete_config("assistants.auth_modes").await.unwrap();
}

#[tokio::test]
async fn malformed_modes_config_refuses_the_merge_and_writes_nothing() {
    let s = PgStore::test_store().await;
    let a = format!("asst_{}", uuid::Uuid::new_v4());
    s.set_config("assistants.auth_modes", "not json").await.unwrap();

    let err = s
        .apply_auth_transition(AuthTransitionWrite {
            surface_kind: "assistant",
            surface_id: &a,
            from_mode: "api_key",
            to_mode: "subscription",
            actor: "user",
            reason: None,
        })
        .await
        .unwrap_err();
    assert!(err.contains("malformed"), "names the malformed config: {err}");
    assert_eq!(
        s.get_config("assistants.auth_modes").await.unwrap().as_deref(),
        Some("not json"),
        "the malformed value is left untouched for the user to fix"
    );
    assert!(s.auth_transitions("assistant", &a, 10).await.unwrap().is_empty());

    s.delete_config("assistants.auth_modes").await.unwrap();
}

#[tokio::test]
async fn transition_on_unknown_router_errors_and_writes_nothing() {
    let s = PgStore::test_store().await;
    let name = format!("missing_{}", uuid::Uuid::new_v4());
    let err = s
        .apply_auth_transition(AuthTransitionWrite {
            surface_kind: "router",
            surface_id: &name,
            from_mode: "api_key",
            to_mode: "subscription",
            actor: "user",
            reason: None,
        })
        .await
        .unwrap_err();
    assert!(err.contains(&name), "names the unknown router: {err}");
    assert!(s.auth_transitions("router", &name, 10).await.unwrap().is_empty());
}
