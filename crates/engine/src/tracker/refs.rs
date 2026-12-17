//! tracker_tasks rows → dojo-protocol `IssueRef`s (#19 phase 2.1): the
//! production mapping sibling daemons (relay) consume. Rows that cannot
//! form an honest ref (no repo scope, unmapped state, unparseable URL
//! parts) are skipped — never fabricated.

use dojo_protocol::{IssueRef, IssueState};
use sensei_store::pg_store::PgStore;
use sensei_store::pg_store::trackers::TrackerTaskRefRow;

/// Map one stored task row to its wire reference, or `None` when the row
/// cannot form an honest one: no repo scope, a state neither the
/// normalized category nor the provider status text maps, or a key
/// whose issue number does not parse.
pub fn issue_ref(row: &TrackerTaskRefRow) -> Option<IssueRef> {
    let repo_key = row.scope.clone()?;
    let state = row
        .status_category
        .as_deref()
        .and_then(IssueState::from_status_category)
        .or_else(|| match row.status.as_deref() {
            Some("open") | Some("opened") | Some("OPEN") => Some(IssueState::Open),
            Some("closed") | Some("CLOSED") => Some(IssueState::Closed),
            _ => None,
        })?;
    let url = issue_url(row, &repo_key)?;
    Some(IssueRef {
        id: row.id.to_string(),
        provider: row.provider.clone(),
        external_id: row.external_id.clone(),
        key: row.key.clone(),
        title: match &row.summary {
            Some(s) => s.clone(),
            None => row.key.clone(),
        },
        state,
        url,
        repo_key,
    })
}

fn issue_url(row: &TrackerTaskRefRow, repo_key: &str) -> Option<String> {
    match row.provider.as_str() {
        "github" => {
            let n = issue_number(&row.key)?;
            Some(format!("https://{repo_key}/issues/{n}"))
        }
        "gitlab" => {
            let n = issue_number(&row.key)?;
            Some(format!("https://{repo_key}/-/issues/{n}"))
        }
        "jira" => Some(format!(
            "{}/browse/{}",
            row.base_url.trim_end_matches('/'),
            row.key
        )),
        _ => None,
    }
}

/// The trailing `#<number>` of a forge issue key (`org/repo#42`).
fn issue_number(key: &str) -> Option<&str> {
    let n = key.rsplit('#').next()?;
    if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
        Some(n)
    } else {
        None
    }
}

/// Every mappable live issue of a workspace, as wire references.
pub async fn issue_refs_for_workspace(
    pg: &PgStore,
    workspace_id: uuid::Uuid,
) -> Result<Vec<IssueRef>, String> {
    Ok(pg.tracker_task_refs_for_workspace(workspace_id)
        .await?
        .iter()
        .filter_map(issue_ref)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::issue_ref;
    use sensei_store::pg_store::trackers::TrackerTaskRefRow;

    fn row(provider: &str, key: &str, scope: Option<&str>) -> TrackerTaskRefRow {
        TrackerTaskRefRow {
            id: uuid::Uuid::nil(),
            provider: provider.to_string(),
            base_url: "https://jira.example.com".to_string(),
            external_id: "42".to_string(),
            key: key.to_string(),
            summary: Some("Fix the thing".to_string()),
            status: Some("open".to_string()),
            status_category: Some("new".to_string()),
            scope: scope.map(str::to_string),
        }
    }

    #[test]
    fn github_row_maps_url_state_and_scope() {
        let r = row("github", "sensei-hq/sensei-core#42", Some("github.com/sensei-hq/sensei-core"));
        let issue = issue_ref(&r).expect("github row maps");
        assert_eq!(issue.provider, "github");
        assert_eq!(issue.external_id, "42");
        assert_eq!(issue.title, "Fix the thing");
        assert_eq!(issue.url, "https://github.com/sensei-hq/sensei-core/issues/42");
        assert_eq!(issue.repo_key, "github.com/sensei-hq/sensei-core");
        assert_eq!(issue.state, dojo_protocol::IssueState::Open);
    }

    #[test]
    fn gitlab_closed_maps_done_to_closed_and_dash_url() {
        let mut r = row("gitlab", "group/proj#7", Some("gitlab.com/group/proj"));
        r.status = Some("closed".to_string());
        r.status_category = Some("done".to_string());
        let issue = issue_ref(&r).expect("gitlab row maps");
        assert_eq!(issue.state, dojo_protocol::IssueState::Closed);
        assert_eq!(issue.url, "https://gitlab.com/group/proj/-/issues/7");
    }

    #[test]
    fn jira_url_is_browse_by_key() {
        let r = row("jira", "AUTH-123", None);
        let mut r = r;
        r.scope = Some("jira:auth".to_string());
        let issue = issue_ref(&r).expect("jira row maps");
        assert_eq!(issue.url, "https://jira.example.com/browse/AUTH-123");
    }

    #[test]
    fn unmapped_state_and_missing_scope_skip_the_row() {
        // No scope and no category/status match → no honest ref.
        let mut r = row("github", "o/r#1", None);
        r.status_category = Some("undefined".to_string());
        r.status = Some("weird".to_string());
        assert!(issue_ref(&r).is_none());
        // Scope present but state unmapped → still skipped.
        r.scope = Some("github.com/o/r".to_string());
        assert!(issue_ref(&r).is_none());
        // Non-numeric issue number → no fabricated URL.
        let mut r2 = row("github", "o/r#abc", Some("github.com/o/r"));
        r2.status_category = Some("new".to_string());
        assert!(issue_ref(&r2).is_none());
    }

    #[test]
    fn status_text_fallback_when_category_missing() {
        let mut r = row("github", "o/r#9", Some("github.com/o/r"));
        r.status_category = None;
        r.status = Some("closed".to_string());
        let issue = issue_ref(&r).expect("status fallback maps");
        assert_eq!(issue.state, dojo_protocol::IssueState::Closed);
    }
}
