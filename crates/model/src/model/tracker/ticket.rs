//! One ticket, read live by its key (TG5, D63/D71): the tracker-agnostic read
//! behind MCP `get_ticket`. Nothing read here is stored — description, assignee
//! and acceptance criteria are shown to the assistant and dropped (D71).

use super::{GetTransport, TrackerError, TrackerKind};

/// Where a ticket's acceptance criteria came from, so an empty list says why
/// instead of reading as "this ticket has none".
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceCriteriaSource {
    /// Read from the tracker's configured field.
    Field,
    /// The tracker names no acceptance-criteria field
    /// (`trackers.params.acceptance_criteria_field` is unset).
    NotConfigured,
    /// The field is configured, and this ticket has no value in it.
    FieldAbsent,
}

/// A ticket as the assistant is handed it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TicketDetail {
    pub key: String,
    pub title: String,
    pub description: Option<String>,
    pub acceptance_criteria: Vec<String>,
    pub acceptance_criteria_source: AcceptanceCriteriaSource,
    pub status: Option<String>,
    pub issue_type: Option<String>,
    pub sprint: Option<String>,
    pub assignee: Option<String>,
    pub tracker: TrackerKind,
    pub url: String,
}

/// A live, read-only ticket lookup with the person's own access (D71).
#[async_trait::async_trait]
pub trait TicketReader: Send + Sync {
    /// `Ok(None)`: the tracker has no such ticket. A failed read is an `Err`,
    /// never `Ok(None)` or a placeholder ticket.
    async fn read_ticket(&self, key: &str) -> Result<Option<TicketDetail>, TrackerError>;
}

/// Jira: one issue through the board's own transport and credential.
pub struct JiraTicketReader<'a> {
    pub transport: &'a dyn GetTransport,
    /// The site, e.g. `https://acme.atlassian.net` (the ticket's URL is built on it).
    pub base_url: String,
    /// `trackers.params.acceptance_criteria_field`, e.g. `customfield_10100`.
    pub acceptance_criteria_field: Option<String>,
}

/// The fields the read maps, besides the configured acceptance-criteria field.
const JIRA_FIELDS: [&str; 6] =
    ["summary", "description", "status", "issuetype", "sprint", "assignee"];

#[async_trait::async_trait]
impl TicketReader for JiraTicketReader<'_> {
    async fn read_ticket(&self, key: &str) -> Result<Option<TicketDetail>, TrackerError> {
        let mut fields: Vec<&str> = JIRA_FIELDS.to_vec();
        if let Some(f) = self.acceptance_criteria_field.as_deref() {
            fields.push(f);
        }
        let path = format!("/rest/agile/1.0/issue/{key}");
        let issue = match self.transport.get_json(&path, &[("fields", fields.join(","))]).await {
            Ok(v) => v,
            Err(TrackerError::NotFound) => return Ok(None),
            Err(e) => return Err(e),
        };
        let f = &issue["fields"];
        let text = |v: &serde_json::Value| v.as_str().map(str::to_string);
        let named =
            |v: &serde_json::Value, k: &str| v.get(k).and_then(|n| n.as_str()).map(str::to_string);
        let key = issue["key"].as_str().unwrap_or(key).to_string();
        let title = text(&f["summary"]).ok_or(TrackerError::Decode)?;
        let (acceptance_criteria, acceptance_criteria_source) =
            match self.acceptance_criteria_field.as_deref() {
                None => (Vec::new(), AcceptanceCriteriaSource::NotConfigured),
                Some(id) => match criteria_lines(&f[id]) {
                    lines if lines.is_empty() => (lines, AcceptanceCriteriaSource::FieldAbsent),
                    lines => (lines, AcceptanceCriteriaSource::Field),
                },
            };
        Ok(Some(TicketDetail {
            url: format!("{}/browse/{key}", self.base_url.trim_end_matches('/')),
            key,
            title,
            description: text(&f["description"]).filter(|d| !d.trim().is_empty()),
            acceptance_criteria,
            acceptance_criteria_source,
            status: named(&f["status"], "name"),
            issue_type: named(&f["issuetype"], "name"),
            sprint: named(&f["sprint"], "name"),
            assignee: named(&f["assignee"], "displayName"),
            tracker: TrackerKind::Jira,
        }))
    }
}

/// The criteria in a text field, one per non-empty line, with a leading list
/// bullet (`-`, `*`, `•`) dropped. A list field is read item by item. Anything
/// else (absent, null, a shape this does not know) is no criteria — the caller
/// says `field_absent`, never invents a list.
fn criteria_lines(v: &serde_json::Value) -> Vec<String> {
    let clean = |l: &str| {
        let l = l.trim();
        l.strip_prefix(['-', '*', '•']).map(str::trim).unwrap_or(l).to_string()
    };
    let items: Vec<String> = match v {
        serde_json::Value::String(s) => s.lines().map(clean).collect(),
        serde_json::Value::Array(a) => a.iter().filter_map(|i| i.as_str()).map(clean).collect(),
        _ => Vec::new(),
    };
    items.into_iter().filter(|l| !l.is_empty()).collect()
}
