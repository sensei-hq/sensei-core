//! Linear adapter (#107, D-6): GraphQL board fetch + comment
//! writeback, mirroring `github.rs`. Linear's API is GraphQL-only;
//! reads go through `GetTransport::graphql`, writes are GraphQL
//! mutations over `WriteTransport` envelopes. Auth is the raw API
//! token in `Authorization` (Linear accepts it bare, no `Bearer`).

use sensei_model::model::tracker::graphql::GraphqlQuery;
use sensei_model::model::tracker::{
    AccountRef, ApiToken, Audience, AuthScheme, BoardScope, ConnectParams, Discovered, FieldCheck,
    FieldValue, GetTransport, KnownTask, Link, OwnerLookup, ParamError, PrevState, Report,
    SessionText, Snapshot, SprintRow, TaskRef, TaskRow, TrackerAdapter, TrackerError, TrackerKind,
    ValidateError, Validated, WriteMethod, WriteTransport,
};

pub struct LinearAdapter;

pub const API_BASE: &str = "https://api.linear.app";

const Q_VIEWER: &str = "query LinearViewer { viewer { id name email } }";
const Q_TEAM_BY_KEY: &str = "query LinearTeamByKey($key: String!) { teams(filter: { key: { eq: $key } }, first: 2) { nodes { id name key } } }";
const Q_PROJECT: &str = "query LinearProject($id: ID!) { project(id: $id) { id name } }";
const Q_ISSUES: &str = "query LinearIssues($filter: IssueFilter!, $after: String) { issues(filter: $filter, first: 50, after: $after) { nodes { id identifier title state { name type } assignee { id } createdAt updatedAt cycle { id } } pageInfo { hasNextPage endCursor } } }";
const Q_CYCLES: &str = "query LinearCycles($filter: CycleFilter!) { cycles(filter: $filter, first: 50) { nodes { id name number startsAt endsAt completedAt } } }";
const Q_ISSUE: &str = "query LinearIssue($id: String!) { issue(id: $id) { id identifier title state { name type } assignee { id } createdAt updatedAt cycle { id } team { id } comments { nodes { id body user { id } } } } }";

const M_CREATE: &str = "mutation LinearCommentCreate($issueId: String!, $body: String!) { commentCreate(input: { issueId: $issueId, body: $body }) { success comment { id } } }";
const M_UPDATE: &str = "mutation LinearCommentUpdate($id: String!, $body: String!) { commentUpdate(id: $id, input: { body: $body }) { success } }";

fn text<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

/// `(TEAMKEY, n)` of a Linear identifier like `ENG-123`, or `None`.
/// The team key is 2+ uppercase letters/digits-starting letters in
/// canonical form; matching is case-insensitive on read.
pub fn linear_key(key: &str) -> Option<(String, u64)> {
    let (prefix, digits) = key.split_once('-')?;
    if prefix.is_empty()
        || prefix.len() > 10
        || !prefix.bytes().all(|b| b.is_ascii_alphanumeric())
        || digits.is_empty()
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((prefix.to_ascii_uppercase(), digits.parse().ok()?))
}

fn ts(
    v: &serde_json::Value,
    key: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, TrackerError> {
    match v.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .map(|d| Some(d.with_timezone(&chrono::Utc)))
            .map_err(|_| TrackerError::Decode),
        _ => Err(TrackerError::Decode),
    }
}

/// Linear state `type` → sensei status_category words.
fn status_category(state_type: &str) -> &'static str {
    match state_type {
        "completed" => "done",
        "started" => "indeterminate",
        "backlog" | "triage" | "unstarted" => "new",
        _ => "undefined",
    }
}

fn task_row(issue: &serde_json::Value) -> Result<TaskRow, TrackerError> {
    let identifier = text(issue, "identifier").ok_or(TrackerError::Decode)?;
    let (state_name, state_type) = issue
        .pointer("/state")
        .map(|s| {
            (text(s, "name").unwrap_or("").to_string(), text(s, "type").unwrap_or("").to_string())
        })
        .unwrap_or_default();
    Ok(TaskRow {
        external_id: text(issue, "id").ok_or(TrackerError::Decode)?.to_string(),
        key: identifier.to_ascii_lowercase(),
        scope: None,
        summary: text(issue, "title").map(str::to_string),
        issue_type: None,
        status: if state_name.is_empty() { None } else { Some(state_name) },
        assignee: issue
            .pointer("/assignee/id")
            .and_then(|v| v.as_str())
            .map(|id| AccountRef::new(id.to_string())),
        created_at: ts(issue, "createdAt")?,
        updated_at: ts(issue, "updatedAt")?,
        status_category: Some(status_category(&state_type).to_string()),
        points: None,
    })
}

fn sprint_row(cycle: &serde_json::Value) -> Result<SprintRow, TrackerError> {
    use sensei_model::model::tracker::sprint::SprintState;
    let start_at = ts(cycle, "startsAt")?;
    let end_at = ts(cycle, "endsAt")?;
    let complete_at = ts(cycle, "completedAt")?;
    let now = chrono::Utc::now();
    let state = if complete_at.is_some() {
        SprintState::Closed
    } else if start_at.map(|s| s > now).unwrap_or(false) {
        SprintState::Future
    } else {
        SprintState::Active
    };
    Ok(SprintRow {
        external_id: text(cycle, "id").ok_or(TrackerError::Decode)?.to_string(),
        seq: cycle.get("number").and_then(|n| n.as_i64()).unwrap_or(0),
        name: text(cycle, "name").unwrap_or("").to_string(),
        state,
        start_at,
        end_at,
        complete_at,
    })
}

/// The board's team id from its validated `team:<id>` board_ref.
fn team_id(board: &BoardScope) -> Result<&str, TrackerError> {
    board.board_ref.strip_prefix("team:").filter(|id| !id.is_empty()).ok_or(TrackerError::Decode)
}

fn project_id(board: &BoardScope) -> Option<&str> {
    board.params.get("project_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

async fn viewer(t: &dyn GetTransport) -> Result<serde_json::Value, TrackerError> {
    let q = GraphqlQuery::new(Q_VIEWER, serde_json::json!({}))?;
    t.graphql(&q).await
}

fn owner_from_viewer(v: &serde_json::Value) -> Result<OwnerLookup, TrackerError> {
    let viewer = v.pointer("/viewer").ok_or(TrackerError::Decode)?;
    let id = text(viewer, "id").ok_or(TrackerError::Decode)?;
    Ok(OwnerLookup::Person(AccountRef::new(id.to_string())))
}

#[async_trait::async_trait]
impl TrackerAdapter for LinearAdapter {
    fn kind(&self) -> TrackerKind {
        TrackerKind::Linear
    }

    fn reads_graphql(&self) -> bool {
        true
    }

    fn connect_params(&self, body: &serde_json::Value) -> Result<ConnectParams, ParamError> {
        let text =
            |k: &str| body.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty());
        let token = text("api_token").ok_or(ParamError::TokenRequired)?.to_string();
        let team_key = text("team_key");
        let team_id = text("team_id");
        // The closed ParamError enum has no "team required" arm; a
        // missing team is a connect-input refusal before any network
        // call, reported as InvalidBaseUrl (documented here so the
        // mapping is a choice, not an accident).
        let board_ref = match (team_key, team_id) {
            (_, Some(id)) => format!("team:{id}"),
            (Some(key), None) => key.to_ascii_uppercase(),
            (None, None) => return Err(ParamError::InvalidBaseUrl),
        };
        Ok(ConnectParams {
            base_url: API_BASE.into(),
            board_ref,
            account: String::new(),
            token: ApiToken(token),
            project_key: text("project_id").map(String::from),
            sprint_field: None,
        })
    }

    fn auth(&self, _account: &str, token: &ApiToken) -> AuthScheme {
        AuthScheme::Header { name: "Authorization", token: token.clone() }
    }

    async fn owner(&self, t: &dyn GetTransport) -> Result<OwnerLookup, TrackerError> {
        owner_from_viewer(&viewer(t).await?)
    }

    async fn validate(
        &self,
        t: &dyn GetTransport,
        p: &ConnectParams,
    ) -> Result<Validated, ValidateError> {
        let decode = || ValidateError::Tracker(TrackerError::Decode);
        let v = viewer(t).await.map_err(ValidateError::Tracker)?;
        let owner = owner_from_viewer(&v).map_err(ValidateError::Tracker)?;
        let email = v.pointer("/viewer/email").and_then(|x| x.as_str()).map(str::to_string);
        // Resolve the team: a validated `team:<id>` ref is already an
        // id; anything else is the provisional team key.
        let (team_id, team_name, team_key) = if let Some(id) = p.board_ref.strip_prefix("team:") {
            let q = GraphqlQuery::new(
                "query LinearTeam($id: ID!) { team(id: $id) { id name key } }",
                serde_json::json!({ "id": id }),
            )
            .map_err(ValidateError::Tracker)?;
            let data = t.graphql(&q).await.map_err(ValidateError::Tracker)?;
            let team = data
                .pointer("/team")
                .filter(|x| !x.is_null())
                .ok_or(ValidateError::BoardNotFound)?;
            (
                text(team, "id").ok_or_else(decode)?.to_string(),
                text(team, "name").unwrap_or("").to_string(),
                text(team, "key").unwrap_or("").to_string(),
            )
        } else {
            let q = GraphqlQuery::new(Q_TEAM_BY_KEY, serde_json::json!({ "key": p.board_ref }))
                .map_err(ValidateError::Tracker)?;
            let data = t.graphql(&q).await.map_err(ValidateError::Tracker)?;
            let node = data
                .pointer("/teams/nodes/0")
                .filter(|x| !x.is_null())
                .ok_or(ValidateError::BoardNotFound)?;
            (
                text(node, "id").ok_or_else(decode)?.to_string(),
                text(node, "name").unwrap_or("").to_string(),
                text(node, "key").unwrap_or("").to_string(),
            )
        };
        // Project scope (when connect named one) filters the board
        // and names it; the team's issues alone when none was named.
        let mut params = serde_json::Map::new();
        params.insert("team_id".into(), serde_json::Value::String(team_id.clone()));
        params.insert("team_key".into(), serde_json::Value::String(team_key.clone()));
        let mut board_name = team_name;
        if let Some(project) = p.project_key.as_deref().filter(|s| !s.is_empty()) {
            let q = GraphqlQuery::new(Q_PROJECT, serde_json::json!({ "id": project }))
                .map_err(ValidateError::Tracker)?;
            let data = t.graphql(&q).await.map_err(ValidateError::Tracker)?;
            let proj = data
                .pointer("/project")
                .filter(|x| !x.is_null())
                .ok_or(ValidateError::BoardNotFound)?;
            board_name = text(proj, "name").ok_or_else(decode)?.to_string();
            params.insert("project_id".into(), serde_json::Value::String(project.to_string()));
        }
        Ok(Validated {
            external_scope: if team_key.is_empty() { team_id.clone() } else { team_key },
            board_name,
            owner,
            account: email,
            board_ref: Some(format!("team:{team_id}")),
            params,
        })
    }

    async fn fetch_snapshot(
        &self,
        t: &dyn GetTransport,
        board: &BoardScope,
        _prev: &PrevState,
    ) -> Result<Snapshot, TrackerError> {
        let team = team_id(board)?;
        let mut filter = serde_json::json!({ "team": { "id": { "eq": team } } });
        if let Some(project) = project_id(board) {
            filter["project"] = serde_json::json!({ "id": { "eq": project } });
        }
        // Issues, paged by cursor.
        let mut tasks = Vec::new();
        let mut members: Vec<(String, Option<Vec<String>>)> = Vec::new();
        let mut by_cycle: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut after: Option<String> = None;
        loop {
            let q = GraphqlQuery::new(
                Q_ISSUES,
                serde_json::json!({ "filter": filter, "after": after }),
            )?;
            let data = t.graphql(&q).await?;
            let nodes = data
                .pointer("/issues/nodes")
                .and_then(|v| v.as_array())
                .ok_or(TrackerError::Decode)?;
            for issue in nodes {
                let task = task_row(issue)?;
                if let Some(cycle_id) = issue.pointer("/cycle/id").and_then(|v| v.as_str()) {
                    by_cycle
                        .entry(cycle_id.to_string())
                        .or_default()
                        .push(task.external_id.clone());
                }
                tasks.push(task);
            }
            let has_next = data
                .pointer("/issues/pageInfo/hasNextPage")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !has_next {
                break;
            }
            after = data
                .pointer("/issues/pageInfo/endCursor")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if after.is_none() {
                break;
            }
        }
        // Cycles → sprints (all of them; membership above fills members).
        let q = GraphqlQuery::new(
            Q_CYCLES,
            serde_json::json!({ "filter": { "team": { "id": { "eq": team } } } }),
        )?;
        let data = t.graphql(&q).await?;
        let mut sprints = Vec::new();
        if let Some(nodes) = data.pointer("/cycles/nodes").and_then(|v| v.as_array()) {
            for cycle in nodes {
                let sprint = sprint_row(cycle)?;
                if let Some(ids) = by_cycle.remove(&sprint.external_id) {
                    members.push((sprint.external_id.clone(), Some(ids)));
                } else {
                    members.push((sprint.external_id.clone(), Some(vec![])));
                }
                sprints.push(sprint);
            }
        }
        Ok(Snapshot {
            board_name: None,
            sprints,
            tasks,
            members,
            points_field: None,
            params_extra: serde_json::Map::new(),
        })
    }

    fn match_links(&self, session: &SessionText, known: &[KnownTask]) -> Vec<Link> {
        // Jira's matcher produces canonical `ENG-1` keys while Linear
        // rows store the identifier lowercased (like GitHub's):
        // uppercase the known keys for matching, links stay keyed by
        // external_id either way.
        let upper: Vec<KnownTask> = known
            .iter()
            .map(|k| KnownTask { key: k.key.to_ascii_uppercase(), ..k.clone() })
            .collect();
        crate::tracker::jira::match_keys(session, &upper)
    }

    fn unknown_keys(&self, session: &SessionText, known: &[KnownTask]) -> Vec<String> {
        crate::tracker::jira::unknown_keys_in(session, known)
            .into_iter()
            .map(|k| k.to_ascii_lowercase())
            .collect()
    }

    async fn fetch_tasks(
        &self,
        t: &dyn GetTransport,
        board: &BoardScope,
        keys: &[String],
    ) -> Result<Discovered, TrackerError> {
        let team = team_id(board)?;
        let mut found = Discovered::default();
        for key in keys {
            // A malformed identifier is never requested.
            let Some(_) = linear_key(key) else { continue };
            let q = GraphqlQuery::new(Q_ISSUE, serde_json::json!({ "id": key }))?;
            let data = match t.graphql(&q).await {
                Ok(d) => d,
                Err(TrackerError::NotFound) => continue, // the board does not have this key
                Err(e) => return Err(e),
            };
            let Some(issue) = data.pointer("/issue").filter(|v| !v.is_null()) else {
                continue;
            };
            if issue.pointer("/team/id").and_then(|v| v.as_str()) != Some(team) {
                continue; // another team's board: absent here
            }
            let task = task_row(issue)?;
            if let Some(cycle_id) = issue.pointer("/cycle/id").and_then(|v| v.as_str()) {
                found.members.push((cycle_id.to_string(), task.external_id.clone()));
            }
            found.tasks.push(task);
        }
        Ok(found)
    }

    async fn find_comment(
        &self,
        t: &dyn GetTransport,
        task: &TaskRef<'_>,
        owner: &AccountRef,
    ) -> Result<Option<String>, TrackerError> {
        if linear_key(task.key).is_none() {
            return Err(TrackerError::BadRequest);
        }
        let q = GraphqlQuery::new(Q_ISSUE, serde_json::json!({ "id": task.key }))?;
        let data = t.graphql(&q).await?;
        let issue = data.pointer("/issue").ok_or(TrackerError::Decode)?;
        // Same ticket check (F6b): the id at this address must be ours.
        if text(issue, "id") != Some(task.external_id) {
            return Err(TrackerError::NotFound);
        }
        let nodes = issue
            .pointer("/comments/nodes")
            .and_then(|v| v.as_array())
            .ok_or(TrackerError::Decode)?;
        for comment in nodes.iter().rev() {
            let mine = comment.pointer("/user/id").and_then(|v| v.as_str()) == Some(owner.as_str());
            let marked = text(comment, "body").is_some_and(crate::tracker::writeback::is_marked);
            if mine && marked {
                return Ok(text(comment, "id").map(str::to_string));
            }
        }
        Ok(None)
    }

    async fn create_comment(
        &self,
        w: &dyn WriteTransport,
        task: &TaskRef<'_>,
        report: &Report,
    ) -> Result<String, TrackerError> {
        if linear_key(task.key).is_none() {
            return Err(TrackerError::BadRequest); // a bad key sends nothing
        }
        let body = serde_json::json!({
            "query": M_CREATE,
            "variables": {
                "issueId": task.key,
                "body": crate::tracker::writeback::markdown(report),
            }
        });
        let created = w.send_json(WriteMethod::Post, "/graphql", &[], &body).await?;
        created
            .pointer("/data/commentCreate/comment/id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or(TrackerError::Decode)
    }

    async fn update_comment(
        &self,
        w: &dyn WriteTransport,
        _task: &TaskRef<'_>,
        comment_ref: &str,
        report: &Report,
    ) -> Result<(), TrackerError> {
        if comment_ref.is_empty() || comment_ref.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(TrackerError::BadRequest);
        }
        let body = serde_json::json!({
            "query": M_UPDATE,
            "variables": {
                "id": comment_ref,
                "body": crate::tracker::writeback::markdown(report),
            }
        });
        let updated = w.send_json(WriteMethod::Post, "/graphql", &[], &body).await?;
        if updated.pointer("/data/commentUpdate/success").and_then(|v| v.as_bool()) == Some(true) {
            Ok(())
        } else {
            Err(TrackerError::Decode)
        }
    }

    fn audience_key(&self, _task: &TaskRef<'_>) -> Option<String> {
        None
    }

    async fn audience(&self, _t: &dyn GetTransport, _key: &str) -> Result<Audience, TrackerError> {
        Err(TrackerError::UnsupportedTracker)
    }

    fn field_ref_shape(&self, _field_ref: &str) -> bool {
        false
    }

    async fn check_fields(
        &self,
        _t: &dyn GetTransport,
        _field_refs: &[String],
    ) -> Result<Vec<FieldCheck>, TrackerError> {
        Err(TrackerError::UnsupportedTracker)
    }

    async fn field_in_use(
        &self,
        _t: &dyn GetTransport,
        _board: &BoardScope,
        _field_ref: &str,
    ) -> Result<bool, TrackerError> {
        Err(TrackerError::UnsupportedTracker)
    }

    async fn write_fields(
        &self,
        _w: &dyn WriteTransport,
        _task: &str,
        _fields: &[(String, FieldValue)],
    ) -> Result<(), TrackerError> {
        Err(TrackerError::UnsupportedTracker)
    }

    async fn issue_exists(
        &self,
        t: &dyn GetTransport,
        task: &TaskRef<'_>,
    ) -> Result<bool, TrackerError> {
        if linear_key(task.key).is_none() {
            return Err(TrackerError::BadRequest);
        }
        let q = GraphqlQuery::new(
            "query LinearIssueId($id: String!) { issue(id: $id) { id } }",
            serde_json::json!({ "id": task.key }),
        )?;
        match t.graphql(&q).await {
            Ok(data) => {
                Ok(data.pointer("/issue/id").and_then(|v| v.as_str()) == Some(task.external_id))
            }
            Err(TrackerError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct StubTransport {
        by_op: HashMap<String, serde_json::Value>,
        ops: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl GetTransport for StubTransport {
        async fn get_json(
            &self,
            path: &str,
            _query: &[(&str, String)],
        ) -> Result<serde_json::Value, TrackerError> {
            panic!("linear reads are GraphQL, not REST: {path}")
        }
        async fn graphql(&self, q: &GraphqlQuery) -> Result<serde_json::Value, TrackerError> {
            self.ops.lock().unwrap().push(q.operation().to_string());
            self.by_op.get(q.operation()).cloned().ok_or(TrackerError::NotFound)
        }
    }

    struct WritesStub {
        sent: Mutex<Vec<(WriteMethod, String, serde_json::Value)>>,
        answer: serde_json::Value,
    }

    #[async_trait::async_trait]
    impl WriteTransport for WritesStub {
        async fn send_json(
            &self,
            method: WriteMethod,
            path: &str,
            _query: &[(&str, String)],
            body: &serde_json::Value,
        ) -> Result<serde_json::Value, TrackerError> {
            self.sent.lock().unwrap().push((method, path.to_string(), body.clone()));
            Ok(self.answer.clone())
        }
    }

    fn stub(entries: Vec<(&str, serde_json::Value)>) -> StubTransport {
        StubTransport {
            by_op: entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            ops: Mutex::new(vec![]),
        }
    }

    #[test]
    fn connect_params_requires_token_and_team() {
        let a = LinearAdapter;
        assert_eq!(
            a.connect_params(&serde_json::json!({"team_key": "ENG"})).err(),
            Some(ParamError::TokenRequired)
        );
        assert_eq!(
            a.connect_params(&serde_json::json!({"api_token": "lin_api_x"})).err(),
            Some(ParamError::InvalidBaseUrl),
            "no team named: refused before any network call"
        );
        let ok = a
            .connect_params(&serde_json::json!({
                "api_token": "lin_api_x", "team_key": "eng", "project_id": "p1"
            }))
            .unwrap();
        assert_eq!(ok.base_url, API_BASE);
        assert_eq!(ok.board_ref, "ENG");
        assert_eq!(ok.project_key.as_deref(), Some("p1"));
    }

    #[tokio::test]
    async fn validate_resolves_the_team_key_and_the_viewer() {
        let a = LinearAdapter;
        let t = stub(vec![
            (
                "LinearViewer",
                serde_json::json!({"viewer": {"id": "u1", "name": "Ada", "email": "ada@sensei.test"}}),
            ),
            (
                "LinearTeamByKey",
                serde_json::json!({"teams": {"nodes": [{"id": "t1", "name": "Engineering", "key": "ENG"}]}}),
            ),
        ]);
        let p = a
            .connect_params(&serde_json::json!({"api_token": "lin_api_x", "team_key": "ENG"}))
            .unwrap();
        let v = a.validate(&t, &p).await.unwrap();
        assert_eq!(v.board_ref.as_deref(), Some("team:t1"));
        assert_eq!(v.account.as_deref(), Some("ada@sensei.test"));
        assert_eq!(v.board_name, "Engineering");
        assert_eq!(v.params["team_key"], "ENG");
    }

    #[tokio::test]
    async fn snapshot_maps_issues_cycles_and_members() {
        let a = LinearAdapter;
        let t = stub(vec![
            (
                "LinearIssues",
                serde_json::json!({"issues": {"nodes": [
                    {"id": "i1", "identifier": "ENG-1", "title": "First",
                     "state": {"name": "Done", "type": "completed"},
                     "assignee": {"id": "u1"},
                     "createdAt": "2026-11-01T09:00:00Z", "updatedAt": "2026-11-02T09:00:00Z",
                     "cycle": {"id": "c1"}},
                    {"id": "i2", "identifier": "ENG-2", "title": "Second",
                     "state": {"name": "In Progress", "type": "started"},
                     "assignee": null,
                     "createdAt": "2026-11-03T09:00:00Z", "updatedAt": "2026-11-04T09:00:00Z",
                     "cycle": null}
                ], "pageInfo": {"hasNextPage": false, "endCursor": null}}}),
            ),
            (
                "LinearCycles",
                serde_json::json!({"cycles": {"nodes": [
                    {"id": "c1", "name": "Cycle 12", "number": 12,
                     "startsAt": "2026-11-01T00:00:00Z", "endsAt": "2026-11-29T00:00:00Z",
                     "completedAt": null}
                ]}}),
            ),
        ]);
        let board = BoardScope {
            base_url: API_BASE.into(),
            board_ref: "team:t1".into(),
            params: serde_json::json!({}),
        };
        let snap = a.fetch_snapshot(&t, &board, &PrevState::default()).await.unwrap();
        assert_eq!(snap.tasks.len(), 2);
        assert_eq!(snap.tasks[0].key, "eng-1");
        assert_eq!(snap.tasks[0].external_id, "i1");
        assert_eq!(snap.tasks[0].status_category.as_deref(), Some("done"));
        assert_eq!(snap.tasks[1].status_category.as_deref(), Some("indeterminate"));
        assert_eq!(snap.sprints.len(), 1);
        assert_eq!(snap.sprints[0].seq, 12);
        assert_eq!(snap.members, vec![("c1".to_string(), Some(vec!["i1".to_string()]))]);
    }

    #[tokio::test]
    async fn comment_create_find_update_and_bad_key_sends_nothing() {
        let a = LinearAdapter;
        let task = TaskRef { external_id: "i1", key: "ENG-1" };
        let owner = AccountRef::new("u1");
        let report = Report { title: "Progress".into(), lines: vec!["did a thing".into()] };
        let writes = WritesStub {
            sent: Mutex::new(vec![]),
            answer: serde_json::json!({"data": {"commentCreate": {"success": true, "comment": {"id": "c-new"}}}}),
        };
        let id = a.create_comment(&writes, &task, &report).await.unwrap();
        assert_eq!(id, "c-new");
        let sent = writes.sent.lock().unwrap();
        assert_eq!(sent[0].2["variables"]["issueId"], "ENG-1");
        drop(sent);

        // Bad key: refused before anything is sent.
        let bad = WritesStub { sent: Mutex::new(vec![]), answer: serde_json::json!({}) };
        let bad_task = TaskRef { external_id: "x", key: "not a key" };
        assert_eq!(
            a.create_comment(&bad, &bad_task, &report).await.err(),
            Some(TrackerError::BadRequest)
        );
        assert!(bad.sent.lock().unwrap().is_empty(), "a bad key sends nothing");

        // Find: my marked comment is adopted, a stranger's is not.
        let marker = crate::tracker::writeback::COMMENT_MARKER;
        let t = stub(vec![(
            "LinearIssue",
            serde_json::json!({"issue": {"id": "i1", "comments": {"nodes": [
                {"id": "c-other", "body": format!("{marker}hi"), "user": {"id": "u9"}},
                {"id": "c-mine", "body": format!("{marker}mine"), "user": {"id": "u1"}}
            ]}}}),
        )]);
        assert_eq!(a.find_comment(&t, &task, &owner).await.unwrap().as_deref(), Some("c-mine"));

        let upd = WritesStub {
            sent: Mutex::new(vec![]),
            answer: serde_json::json!({"data": {"commentUpdate": {"success": true}}}),
        };
        a.update_comment(&upd, &task, "c-mine", &report).await.unwrap();
        assert_eq!(upd.sent.lock().unwrap()[0].2["variables"]["id"], "c-mine");
    }

    #[tokio::test]
    async fn issue_exists_and_match_links() {
        let a = LinearAdapter;
        let t = stub(vec![("LinearIssueId", serde_json::json!({"issue": {"id": "someone-else"}}))]);
        let task = TaskRef { external_id: "i1", key: "ENG-1" };
        assert!(!a.issue_exists(&t, &task).await.unwrap(), "another issue at the address is gone");

        let session = SessionText {
            session_id: uuid::Uuid::new_v4(),
            branches: vec!["ada/eng-1-fix-login".into()],
            prompts: vec!["please look at ENG-1 today".into()],
            repo_key: None,
        };
        let known = vec![KnownTask {
            external_id: "i1".into(),
            key: "eng-1".into(),
            scope: None,
            current: true,
        }];
        let links = a.match_links(&session, &known);
        assert!(!links.is_empty(), "branch + prompt mentions link");
        assert!(links.iter().all(|l| l.task_external_id == "i1"));
        assert!(links.iter().map(|l| l.mentions).sum::<u32>() >= 2);
    }
}
