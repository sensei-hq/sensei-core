use crate::pg_store::PgStore;

#[tokio::test]
async fn command_approval_lifecycle_pending_decide_once() {
    let pg = PgStore::test_store().await;
    let id = pg
        .create_command_approval(
            &["rm".to_string(), "-rf".to_string(), "build".to_string()],
            Some("/repo"),
            "not allowlisted (mode: inbox-approve)",
        )
        .await
        .unwrap();

    let pending = pg.list_pending_command_approvals().await.unwrap();
    assert!(
        pending.iter().any(|r| r["id"].as_i64() == Some(id)),
        "new approval must list as pending: {pending:?}"
    );

    assert!(
        pg.decide_command_approval(id, false, "relay:phone").await.unwrap(),
        "first decision transitions"
    );
    assert!(
        !pg.decide_command_approval(id, true, "relay:phone").await.unwrap(),
        "second decision must not transition a decided row"
    );

    let row = pg.get_command_approval(id).await.unwrap().unwrap();
    assert_eq!(row["status"], "denied");
    assert_eq!(row["decidedBy"], "relay:phone");
    assert_eq!(row["argv"][0], "rm");
    assert_eq!(row["argv"][2], "build");
    assert!(row["decidedAt"].is_string(), "decided_at recorded: {row}");
}
