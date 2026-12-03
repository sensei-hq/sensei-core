//! Tests of `sensei_model::model::tracker` that need the daemon's tracker:
//! its adapters, its registry and its test boards. The model crate cannot
//! reach up to them, so they live here.

mod tracker {
    use sensei_model::model::tracker::http::*;
    use sensei_model::model::tracker::*;

    fn jira(host: &str) -> bool {
        crate::tracker::jira::is_jira_cloud_host(host)
    }

    #[test]
    fn canonical_origin_for_valid_jira_urls() {
        for raw in [
            "https://acme.atlassian.net",
            "https://acme.atlassian.net/",
            "https://acme.atlassian.net/jira/",
            "https://ACME.atlassian.net:443/jira/?x=1#y",
        ] {
            assert_eq!(
                normalize_base_url(raw, jira),
                Ok("https://acme.atlassian.net".into()),
                "{raw}"
            );
        }
    }

    #[test]
    fn rejects_unsafe_or_foreign_urls() {
        for raw in [
            "http://acme.atlassian.net",
            "http://localhost",
            "https://localhost",
            "https://evil.com",
            "https://1.2.3.4",
            "https://[::1]",
            "https://u:p@acme.atlassian.net",
            "https://acme.atlassian.net:8443",
            "https://atlassian.net",
            "https://acme.atlassian.net.evil.com",
            "https://acme.atlassian.net.",
            "ftp://acme.atlassian.net",
            "not a url",
            "",
        ] {
            assert_eq!(
                normalize_base_url(raw, jira),
                Err(InvalidBaseUrl),
                "{raw:?} must be rejected"
            );
        }
    }

    #[test]
    fn a_trailing_dot_is_refused_by_the_shared_rule() {
        // A permissive predicate, so only the shared rule can refuse (§G5.1, D19).
        for raw in ["https://localhost.", "https://x.local.", "https://gitlab.example.com."] {
            assert_eq!(normalize_base_url(raw, |_| true), Err(InvalidBaseUrl), "{raw}");
        }
        assert_eq!(
            normalize_base_url("https://gitlab.example.com", |_| true),
            Ok("https://gitlab.example.com".into())
        );
    }

    #[test]
    fn jira_reads_history_and_writes_back_and_an_unknown_kind_is_an_error() {
        assert_eq!(
            crate::tracker::capabilities_of_kind("jira"),
            Ok(Capabilities { history: true, comment: true, fields: true })
        );
        assert!(crate::tracker::capabilities_of_kind("not-a-kind").is_err());
    }

    /// TG5: every link source the daemon writes is a label of `sensei.link_source`
    /// (a missing one is a failed insert at runtime), and `fetch` is one of them.
    #[test]
    fn every_link_source_is_a_label_of_the_ddl_enum() {
        let labels = crate::tracker::test_support::ddl_enum_labels("link_source");
        for s in [LinkSource::Branch, LinkSource::Prompt, LinkSource::Fetch] {
            assert!(
                labels.iter().any(|l| l == s.as_str()),
                "{} is not a link_source label",
                s.as_str()
            );
        }
        assert_eq!(LinkSource::Fetch.as_str(), "fetch");
    }

    #[test]
    fn every_error_code_is_a_label_of_the_ddl_enum_and_vice_versa() {
        let labels = crate::tracker::test_support::ddl_enum_labels("tracker_error");
        let codes: Vec<&str> = TrackerError::ALL.iter().map(|e| e.code()).collect();
        assert_eq!(
            labels, codes,
            "TrackerError and sensei.tracker_error must list the same labels in the same order"
        );
    }

    #[test]
    fn owner_states_are_exactly_the_ddl_enum_labels() {
        let labels = crate::tracker::test_support::ddl_enum_labels("tracker_owner_state");
        let ours: Vec<&str> = TrackerOwnerState::ALL.iter().map(|o| o.as_str()).collect();
        assert_eq!(labels, ours);
        for o in TrackerOwnerState::ALL {
            assert_eq!(TrackerOwnerState::parse(o.as_str()), Some(o));
        }
        assert_eq!(TrackerOwnerState::parse("person"), None);
    }

    #[test]
    fn the_design_dbml_lists_each_tracker_table_with_the_columns_of_its_ddl() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../database");
        let dbml = std::fs::read_to_string(format!("{root}/design.dbml")).unwrap();
        for table in
            ["trackers", "tracker_tasks", "sprints", "tracker_task_sprints", "tracker_fields"]
        {
            let ddl =
                std::fs::read_to_string(format!("{root}/ddl/table/sensei/{table}.ddl")).unwrap();
            assert_eq!(
                crate::tracker::test_support::dbml_columns(&dbml, table),
                crate::tracker::test_support::ddl_columns(&ddl, table),
                "design.dbml's sensei.{table} must list the DDL's columns, in order"
            );
        }
    }
}

mod ticket {
    use crate::tracker::test_support::FakeBoard;
    use sensei_model::model::tracker::ticket::*;
    use sensei_model::model::tracker::{TrackerError, TrackerKind};
    use serde_json::json;

    const ISSUE: &str = "/rest/agile/1.0/issue/AUTH-7";

    fn issue(fields: serde_json::Value) -> serde_json::Value {
        json!({"id": "10007", "key": "AUTH-7", "fields": fields})
    }

    fn full_fields() -> serde_json::Value {
        json!({
            "summary": "Lock the session token to its device",
            "description": "A stolen token must not work elsewhere.",
            "status": {"name": "In Progress"},
            "issuetype": {"name": "Story"},
            "sprint": {"id": 31, "name": "Sprint 31"},
            "assignee": {"displayName": "Ada Lovelace"},
            "customfield_10100": "- the token carries the device id\n* a second device is refused\n\n  ",
        })
    }

    fn reader<'a>(board: &'a FakeBoard, ac_field: Option<&str>) -> JiraTicketReader<'a> {
        JiraTicketReader {
            transport: board,
            base_url: "https://acme.atlassian.net".into(),
            acceptance_criteria_field: ac_field.map(String::from),
        }
    }

    #[tokio::test]
    async fn reads_one_ticket_by_key() {
        let board = FakeBoard::standard().with(ISSUE, 0, issue(full_fields()));
        let t = reader(&board, Some("customfield_10100")).read_ticket("AUTH-7").await.unwrap();
        assert_eq!(
            t,
            Some(TicketDetail {
                key: "AUTH-7".into(),
                title: "Lock the session token to its device".into(),
                description: Some("A stolen token must not work elsewhere.".into()),
                acceptance_criteria: vec![
                    "the token carries the device id".into(),
                    "a second device is refused".into(),
                ],
                acceptance_criteria_source: AcceptanceCriteriaSource::Field,
                status: Some("In Progress".into()),
                issue_type: Some("Story".into()),
                sprint: Some("Sprint 31".into()),
                assignee: Some("Ada Lovelace".into()),
                tracker: TrackerKind::Jira,
                url: "https://acme.atlassian.net/browse/AUTH-7".into(),
            })
        );
        assert_eq!(board.calls(), vec![ISSUE.to_string()], "one live read, of that issue");
    }

    /// The read asks for the fields it maps — including the acceptance-criteria
    /// field when one is configured — and nothing it does not use.
    #[tokio::test]
    async fn the_read_asks_for_the_fields_it_maps() {
        let board = FakeBoard::standard().with(ISSUE, 0, issue(full_fields()));
        reader(&board, Some("customfield_10100")).read_ticket("AUTH-7").await.unwrap();
        let q = board.query_of(ISSUE).expect("asked");
        let fields = q.iter().find(|(k, _)| k == "fields").map(|(_, v)| v.clone()).unwrap();
        let mut asked: Vec<&str> = fields.split(',').collect();
        asked.sort();
        assert_eq!(
            asked,
            [
                "assignee",
                "customfield_10100",
                "description",
                "issuetype",
                "sprint",
                "status",
                "summary"
            ]
        );
    }

    #[tokio::test]
    async fn a_ticket_the_tracker_does_not_have_is_none() {
        let board = FakeBoard::standard();
        assert_eq!(reader(&board, None).read_ticket("AUTH-404").await.unwrap(), None);
    }

    /// A failed read is the caller's error: never `None` (which reads as "no such
    /// ticket") and never a placeholder ticket.
    #[tokio::test]
    async fn a_failed_read_is_an_error_not_a_missing_ticket() {
        for e in [TrackerError::Unauthorized, TrackerError::RateLimited, TrackerError::Transport] {
            let board = FakeBoard::standard().fail(ISSUE, e);
            assert_eq!(reader(&board, None).read_ticket("AUTH-7").await, Err(e), "{e:?}");
        }
    }

    /// Acceptance criteria are never invented: with no field configured the list
    /// is empty and says so; with the field configured but empty on this ticket
    /// the list is empty and says that instead.
    #[tokio::test]
    async fn acceptance_criteria_say_why_they_are_empty() {
        let board = FakeBoard::standard().with(ISSUE, 0, issue(full_fields()));
        let t = reader(&board, None).read_ticket("AUTH-7").await.unwrap().unwrap();
        assert_eq!(
            (t.acceptance_criteria, t.acceptance_criteria_source),
            (vec![], AcceptanceCriteriaSource::NotConfigured)
        );

        let mut fields = full_fields();
        fields["customfield_10100"] = serde_json::Value::Null;
        let board = FakeBoard::standard().with(ISSUE, 0, issue(fields));
        let t =
            reader(&board, Some("customfield_10100")).read_ticket("AUTH-7").await.unwrap().unwrap();
        assert_eq!(
            (t.acceptance_criteria, t.acceptance_criteria_source),
            (vec![], AcceptanceCriteriaSource::FieldAbsent)
        );
    }

    /// Fields a ticket does not have are absent, never a stand-in value.
    #[tokio::test]
    async fn a_sparse_ticket_reads_as_sparse() {
        let board = FakeBoard::standard().with(ISSUE, 0, issue(json!({"summary": "Bare"})));
        let t = reader(&board, None).read_ticket("AUTH-7").await.unwrap().unwrap();
        assert_eq!(
            (t.title.as_str(), t.description, t.status, t.issue_type, t.sprint, t.assignee),
            ("Bare", None, None, None, None, None)
        );
    }
}
