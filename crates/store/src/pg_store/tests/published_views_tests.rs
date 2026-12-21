//! The host's read contract for add-ons (relay spec E4): the `published` views an
//! add-on reads instead of a host table. A column here is a promise to every add-on,
//! so each view's columns are pinned — changing one is a contract change, made on
//! purpose with this test, never as a side effect of reshaping a host table.

use crate::pg_store::PgStore;

const CONTRACT: &[(&str, &[(&str, &str)])] = &[
    (
        "tracker_tickets",
        &[
            ("id", "uuid"),
            ("key", "text"),
            ("summary", "text"),
            ("issue_type", "text"),
            ("removed_at", "timestamp with time zone"),
            ("workspace_id", "uuid"),
            ("tracker_kind", "text"),
        ],
    ),
    ("tracker_ticket_keys", &[("ticket_id", "uuid"), ("key", "text")]),
    ("workspaces", &[("id", "uuid"), ("name", "text")]),
    ("checkouts", &[("abs_path", "text"), ("kind", "text"), ("repo_key", "text")]),
    (
        "command_approvals",
        &[
            ("id", "bigint"),
            ("argv", "jsonb"),
            ("cwd", "text"),
            ("reason", "text"),
            ("status", "text"),
            ("decided_by", "text"),
            ("created_at", "timestamp with time zone"),
            ("decided_at", "timestamp with time zone"),
        ],
    ),
];

#[tokio::test]
async fn the_published_views_hold_their_contracted_columns() {
    let pg = PgStore::test_store().await;
    let views: Vec<String> = sqlx_core::query_scalar::query_scalar(
        "select table_name::text from information_schema.views
          where table_schema = 'published' order by 1",
    )
    .fetch_all(pg.pool())
    .await
    .unwrap();
    let mut want: Vec<&str> = CONTRACT.iter().map(|(v, _)| *v).collect();
    want.sort_unstable();
    assert_eq!(views, want, "the published views are exactly the contracted ones");
    for (view, columns) in CONTRACT {
        let got: Vec<(String, String)> = sqlx_core::query_as::query_as(
            "select column_name::text, data_type::text from information_schema.columns
              where table_schema = 'published' and table_name = $1 order by ordinal_position",
        )
        .bind(view)
        .fetch_all(pg.pool())
        .await
        .unwrap();
        let want: Vec<(String, String)> =
            columns.iter().map(|(c, t)| (c.to_string(), t.to_string())).collect();
        assert_eq!(got, want, "published.{view} changed its columns");
    }
}
