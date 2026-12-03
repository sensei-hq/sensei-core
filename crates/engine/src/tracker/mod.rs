//! Issue-tracker integrations: Jira first, behind a provider-neutral seam so
//! another tracker (GitLab) is one more adapter, not a rewrite.
//!
//! Spec: `docs/spec/daemon/tracker-jira-linkage.md`. Provider knowledge lives in
//! the adapter modules (`jira`); everything else here is provider-neutral, and
//! every SQL statement lives in `db::pg_store::trackers`.

pub mod connect;
pub mod discover;
pub mod forge;
pub mod github;
pub mod gitlab;
pub mod history;
pub mod jira;
pub mod runtime;
pub mod secret;
pub mod sync;
pub mod transport;
pub mod usage;
pub mod writeback;

use sensei_model::model::tracker::{Capabilities, TrackerAdapter, TrackerKind};

/// The capabilities of the adapter registered for `kind`. An unregistered kind is an
/// error, never a guess.
pub fn capabilities_of_kind(kind: &str) -> Result<Capabilities, String> {
    TrackerKind::parse(kind)
        .and_then(adapter_for_kind)
        .map(|a| a.capabilities())
        .ok_or_else(|| format!("no adapter registered for tracker kind {kind:?}"))
}

/// The registered adapters — the only place a new tracker is added.
pub fn adapters() -> &'static [&'static dyn TrackerAdapter] {
    &[&jira::JiraAdapter, &gitlab::GitlabAdapter, &github::GithubAdapter]
}

/// The adapter for a kind, if one is registered.
pub fn adapter_for_kind(kind: TrackerKind) -> Option<&'static dyn TrackerAdapter> {
    adapters().iter().copied().find(|a| a.kind() == kind)
}

#[cfg(test)]
mod model_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use sensei_model::model::tracker::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// A second, non-Jira adapter: GitLab-like `#12` keys relative to a project
    /// scope, and iteration-named sprints. The coordinator must handle it unchanged
    /// (gate 1l). Leaked so it is `'static`, like a registered adapter.
    pub struct FakeAdapter {
        pub scopes: [String; 2],
        /// What `validate` returns; `None` is `BoardNotFound`.
        pub validated: Option<Validated>,
        /// What `fetch_snapshot` reports in `params_extra`.
        pub params_extra: serde_json::Map<String, serde_json::Value>,
        pub capabilities: Capabilities,
    }

    pub fn fake_adapter(scopes: [String; 2]) -> &'static FakeAdapter {
        leak(FakeAdapter { scopes, ..FakeAdapter::gitlab_like() })
    }

    impl FakeAdapter {
        /// No scopes, no validate result, no extra params, and every capability.
        pub fn gitlab_like() -> Self {
            FakeAdapter {
                scopes: [String::new(), String::new()],
                validated: None,
                params_extra: serde_json::Map::new(),
                capabilities: Capabilities { history: true, comment: true, fields: true },
            }
        }
    }

    /// A GET transport with canned answers by path, recording each request as
    /// `path` or `path?k=v&…` (the query in the order sent). An unknown path panics, so a
    /// test never passes on a guess.
    #[derive(Default)]
    pub struct Canned {
        answers: std::collections::HashMap<String, Result<serde_json::Value, TrackerError>>,
        pub calls: Mutex<Vec<String>>,
    }

    impl Canned {
        /// Answer one exact request, `path?k=v&…` as [`calls`](Self::calls) records it,
        /// ahead of any answer for its bare path.
        pub fn answer_request(mut self, request: &str, body: serde_json::Value) -> Self {
            self.answers.insert(request.into(), Ok(body));
            self
        }
        pub fn answer(mut self, path: &str, body: serde_json::Value) -> Self {
            self.answers.insert(path.into(), Ok(body));
            self
        }
        pub fn fail(mut self, path: &str, e: TrackerError) -> Self {
            self.answers.insert(path.into(), Err(e));
            self
        }
        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl GetTransport for Canned {
        async fn get_json(
            &self,
            path: &str,
            query: &[(&str, String)],
        ) -> Result<serde_json::Value, TrackerError> {
            let q: Vec<String> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let call =
                if q.is_empty() { path.to_string() } else { format!("{path}?{}", q.join("&")) };
            let answer = self.answers.get(&call).or_else(|| self.answers.get(path)).cloned();
            self.calls.lock().unwrap().push(call);
            answer.unwrap_or_else(|| panic!("no answer for GET {path}"))
        }
    }

    /// A write transport with canned answers by verb and path, recording each send as
    /// `(verb, path, body)`. An unknown send panics.
    #[derive(Default)]
    pub struct CannedWrites {
        answers: std::collections::HashMap<
            (WriteMethod, String),
            Result<serde_json::Value, TrackerError>,
        >,
        sent: Mutex<Vec<(WriteMethod, String, serde_json::Value)>>,
    }

    impl CannedWrites {
        pub fn answer(
            mut self,
            method: WriteMethod,
            path: &str,
            answer: Result<serde_json::Value, TrackerError>,
        ) -> Self {
            self.answers.insert((method, path.into()), answer);
            self
        }
        pub fn sent(&self) -> Vec<(WriteMethod, String, serde_json::Value)> {
            self.sent.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl WriteTransport for CannedWrites {
        async fn send_json(
            &self,
            method: WriteMethod,
            path: &str,
            _query: &[(&str, String)],
            body: &serde_json::Value,
        ) -> Result<serde_json::Value, TrackerError> {
            self.sent.lock().unwrap().push((method, path.into(), body.clone()));
            self.answers
                .get(&(method, path.to_string()))
                .unwrap_or_else(|| panic!("no answer for {method:?} {path}"))
                .clone()
        }
    }

    /// What a [`JiraDelegate`]'s repository visibility answers, per repository, and which
    /// repositories it was asked about. A ticket not placed with
    /// [`in_repo`](Self::in_repo) is in `acme/platform`, answered by `answer`.
    pub struct AudienceScript {
        pub answer: Mutex<Result<sensei_model::model::tracker::Audience, TrackerError>>,
        repos: std::collections::HashMap<
            String,
            (String, Result<sensei_model::model::tracker::Audience, TrackerError>),
        >,
        asked: Mutex<Vec<String>>,
    }

    impl AudienceScript {
        pub fn answering(
            answer: Result<sensei_model::model::tracker::Audience, TrackerError>,
        ) -> Self {
            AudienceScript {
                answer: Mutex::new(answer),
                repos: HashMap::new(),
                asked: Mutex::new(Vec::new()),
            }
        }
        /// Put ticket `external_id` in `repo`, whose visibility answers `answer`.
        pub fn in_repo(
            mut self,
            external_id: &str,
            repo: &str,
            answer: Result<sensei_model::model::tracker::Audience, TrackerError>,
        ) -> Self {
            self.repos.insert(external_id.into(), (repo.into(), answer));
            self
        }
        pub fn arc(self) -> Arc<Self> {
            Arc::new(self)
        }
        fn repo_of(&self, external_id: &str) -> String {
            self.repos.get(external_id).map_or_else(|| "acme/platform".into(), |(r, _)| r.clone())
        }
        fn answer_for(
            &self,
            repo: &str,
        ) -> Result<sensei_model::model::tracker::Audience, TrackerError> {
            match self.repos.values().find(|(r, _)| r == repo) {
                Some((_, a)) => *a,
                None => *self.answer.lock().unwrap(),
            }
        }
        /// How many visibility reads were made.
        pub fn calls(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
        /// The repositories asked about, in order.
        pub fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    /// Jira in every respect but two hooks: links that break the `mentions > 0` check,
    /// and tickets in repositories whose visibility an [`AudienceScript`] answers, as a
    /// forge's would (tracker-forge-comment-writeback F7).
    #[derive(Default)]
    pub struct JiraDelegate {
        pub broken_links: bool,
        pub audience: Option<Arc<AudienceScript>>,
    }

    impl JiraDelegate {
        pub fn broken_links() -> &'static JiraDelegate {
            Box::leak(Box::new(JiraDelegate { broken_links: true, audience: None }))
        }
        pub fn with_audience(script: Arc<AudienceScript>) -> &'static JiraDelegate {
            Box::leak(Box::new(JiraDelegate { broken_links: false, audience: Some(script) }))
        }
    }

    #[async_trait::async_trait]
    impl sensei_model::model::tracker::TrackerAdapter for JiraDelegate {
        fn kind(&self) -> sensei_model::model::tracker::TrackerKind {
            crate::tracker::jira::JiraAdapter.kind()
        }
        fn capabilities(&self) -> sensei_model::model::tracker::Capabilities {
            crate::tracker::jira::JiraAdapter.capabilities()
        }
        fn audience_key(&self, task: &sensei_model::model::tracker::TaskRef<'_>) -> Option<String> {
            self.audience.as_ref().map(|s| s.repo_of(task.external_id))
        }
        async fn audience(
            &self,
            _t: &dyn GetTransport,
            key: &str,
        ) -> Result<sensei_model::model::tracker::Audience, TrackerError> {
            let script = self.audience.as_ref().ok_or(TrackerError::UnsupportedTracker)?;
            script.asked.lock().unwrap().push(key.into());
            script.answer_for(key)
        }
        async fn board_terms(
            &self,
            t: &dyn GetTransport,
            board: &BoardScope,
        ) -> Result<sensei_model::model::tracker::BoardTerms, TrackerError> {
            crate::tracker::jira::JiraAdapter.board_terms(t, board).await
        }
        async fn changelog(
            &self,
            t: &dyn GetTransport,
            issue_external_id: &str,
            sprint_field: Option<&str>,
            estimation_field: Option<&str>,
        ) -> Result<Vec<sensei_model::model::tracker::ChangeRow>, TrackerError> {
            crate::tracker::jira::JiraAdapter
                .changelog(t, issue_external_id, sprint_field, estimation_field)
                .await
        }
        fn connect_params(
            &self,
            body: &serde_json::Value,
        ) -> Result<
            sensei_model::model::tracker::ConnectParams,
            sensei_model::model::tracker::ParamError,
        > {
            crate::tracker::jira::JiraAdapter.connect_params(body)
        }
        fn auth(
            &self,
            account: &str,
            token: &sensei_model::model::tracker::ApiToken,
        ) -> sensei_model::model::tracker::AuthScheme {
            crate::tracker::jira::JiraAdapter.auth(account, token)
        }
        async fn owner(
            &self,
            t: &dyn GetTransport,
        ) -> Result<sensei_model::model::tracker::OwnerLookup, TrackerError> {
            crate::tracker::jira::JiraAdapter.owner(t).await
        }
        async fn find_comment(
            &self,
            t: &dyn GetTransport,
            task: &sensei_model::model::tracker::TaskRef<'_>,
            owner: &sensei_model::model::tracker::AccountRef,
        ) -> Result<Option<String>, TrackerError> {
            crate::tracker::jira::JiraAdapter.find_comment(t, task, owner).await
        }
        async fn create_comment(
            &self,
            w: &dyn sensei_model::model::tracker::WriteTransport,
            task: &sensei_model::model::tracker::TaskRef<'_>,
            report: &sensei_model::model::tracker::Report,
        ) -> Result<String, TrackerError> {
            crate::tracker::jira::JiraAdapter.create_comment(w, task, report).await
        }
        async fn update_comment(
            &self,
            w: &dyn sensei_model::model::tracker::WriteTransport,
            task: &sensei_model::model::tracker::TaskRef<'_>,
            comment: &str,
            report: &sensei_model::model::tracker::Report,
        ) -> Result<(), TrackerError> {
            crate::tracker::jira::JiraAdapter.update_comment(w, task, comment, report).await
        }
        async fn issue_exists(
            &self,
            t: &dyn GetTransport,
            task: &sensei_model::model::tracker::TaskRef<'_>,
        ) -> Result<bool, TrackerError> {
            crate::tracker::jira::JiraAdapter.issue_exists(t, task).await
        }
        fn field_ref_shape(&self, f: &str) -> bool {
            crate::tracker::jira::JiraAdapter.field_ref_shape(f)
        }
        async fn check_fields(
            &self,
            t: &dyn GetTransport,
            f: &[String],
        ) -> Result<Vec<sensei_model::model::tracker::FieldCheck>, TrackerError> {
            crate::tracker::jira::JiraAdapter.check_fields(t, f).await
        }
        async fn field_in_use(
            &self,
            t: &dyn GetTransport,
            b: &BoardScope,
            f: &str,
        ) -> Result<bool, TrackerError> {
            crate::tracker::jira::JiraAdapter.field_in_use(t, b, f).await
        }
        async fn write_fields(
            &self,
            w: &dyn sensei_model::model::tracker::WriteTransport,
            task: &str,
            f: &[(String, sensei_model::model::tracker::FieldValue)],
        ) -> Result<(), TrackerError> {
            crate::tracker::jira::JiraAdapter.write_fields(w, task, f).await
        }
        async fn validate(
            &self,
            t: &dyn GetTransport,
            p: &sensei_model::model::tracker::ConnectParams,
        ) -> Result<
            sensei_model::model::tracker::Validated,
            sensei_model::model::tracker::ValidateError,
        > {
            crate::tracker::jira::JiraAdapter.validate(t, p).await
        }
        async fn fetch_snapshot(
            &self,
            t: &dyn GetTransport,
            board: &BoardScope,
            prev: &sensei_model::model::tracker::PrevState,
        ) -> Result<sensei_model::model::tracker::Snapshot, TrackerError> {
            crate::tracker::jira::JiraAdapter.fetch_snapshot(t, board, prev).await
        }
        fn match_links(
            &self,
            session: &sensei_model::model::tracker::SessionText,
            known: &[sensei_model::model::tracker::KnownTask],
        ) -> Vec<sensei_model::model::tracker::Link> {
            let links = crate::tracker::jira::JiraAdapter.match_links(session, known);
            if !self.broken_links {
                return links;
            }
            links
                .into_iter()
                .map(|l| sensei_model::model::tracker::Link { mentions: 0, ..l })
                .collect()
        }
        fn unknown_keys(
            &self,
            session: &sensei_model::model::tracker::SessionText,
            known: &[sensei_model::model::tracker::KnownTask],
        ) -> Vec<String> {
            crate::tracker::jira::JiraAdapter.unknown_keys(session, known)
        }
        async fn fetch_tasks(
            &self,
            t: &dyn GetTransport,
            board: &BoardScope,
            keys: &[String],
        ) -> Result<sensei_model::model::tracker::Discovered, TrackerError> {
            crate::tracker::jira::JiraAdapter.fetch_tasks(t, board, keys).await
        }
    }

    /// A pass's IO with nothing behind it: a run that reaches the keyring fails.
    pub fn empty_pass_io() -> crate::tracker::writeback::PassIo {
        crate::tracker::writeback::PassIo {
            secrets: std::sync::Arc::new(
                crate::tracker::secret::test_support::MemoryStore::default(),
            ),
            transports: std::sync::Arc::new(
                crate::tracker::runtime::test_support::FakeFactory::default(),
            ),
        }
    }

    /// `'static`, like a registered adapter.
    pub fn leak(a: FakeAdapter) -> &'static FakeAdapter {
        Box::leak(Box::new(a))
    }

    #[async_trait::async_trait]
    impl sensei_model::model::tracker::TrackerAdapter for FakeAdapter {
        fn kind(&self) -> sensei_model::model::tracker::TrackerKind {
            sensei_model::model::tracker::TrackerKind::Jira
        }
        fn capabilities(&self) -> Capabilities {
            self.capabilities
        }
        fn connect_params(
            &self,
            _body: &serde_json::Value,
        ) -> Result<
            sensei_model::model::tracker::ConnectParams,
            sensei_model::model::tracker::ParamError,
        > {
            Err(sensei_model::model::tracker::ParamError::InvalidBaseUrl)
        }
        fn auth(
            &self,
            account: &str,
            token: &sensei_model::model::tracker::ApiToken,
        ) -> sensei_model::model::tracker::AuthScheme {
            sensei_model::model::tracker::AuthScheme::Basic {
                user: account.into(),
                token: token.clone(),
            }
        }
        async fn owner(
            &self,
            _t: &dyn GetTransport,
        ) -> Result<sensei_model::model::tracker::OwnerLookup, TrackerError> {
            Ok(sensei_model::model::tracker::OwnerLookup::Unknown)
        }
        async fn find_comment(
            &self,
            _t: &dyn GetTransport,
            _task: &sensei_model::model::tracker::TaskRef<'_>,
            _owner: &sensei_model::model::tracker::AccountRef,
        ) -> Result<Option<String>, TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        async fn create_comment(
            &self,
            _w: &dyn sensei_model::model::tracker::WriteTransport,
            _task: &sensei_model::model::tracker::TaskRef<'_>,
            _report: &sensei_model::model::tracker::Report,
        ) -> Result<String, TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        async fn update_comment(
            &self,
            _w: &dyn sensei_model::model::tracker::WriteTransport,
            _task: &sensei_model::model::tracker::TaskRef<'_>,
            _comment: &str,
            _report: &sensei_model::model::tracker::Report,
        ) -> Result<(), TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        async fn issue_exists(
            &self,
            _t: &dyn GetTransport,
            _task: &sensei_model::model::tracker::TaskRef<'_>,
        ) -> Result<bool, TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        fn audience_key(
            &self,
            _task: &sensei_model::model::tracker::TaskRef<'_>,
        ) -> Option<String> {
            None
        }
        async fn audience(
            &self,
            _t: &dyn GetTransport,
            _key: &str,
        ) -> Result<sensei_model::model::tracker::Audience, TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        fn field_ref_shape(&self, _f: &str) -> bool {
            false
        }
        async fn check_fields(
            &self,
            _t: &dyn GetTransport,
            _f: &[String],
        ) -> Result<Vec<sensei_model::model::tracker::FieldCheck>, TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        async fn field_in_use(
            &self,
            _t: &dyn GetTransport,
            _b: &BoardScope,
            _f: &str,
        ) -> Result<bool, TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        async fn write_fields(
            &self,
            _w: &dyn sensei_model::model::tracker::WriteTransport,
            _task: &str,
            _f: &[(String, sensei_model::model::tracker::FieldValue)],
        ) -> Result<(), TrackerError> {
            Err(TrackerError::UnsupportedTracker)
        }
        async fn validate(
            &self,
            _t: &dyn GetTransport,
            _p: &sensei_model::model::tracker::ConnectParams,
        ) -> Result<
            sensei_model::model::tracker::Validated,
            sensei_model::model::tracker::ValidateError,
        > {
            self.validated.clone().ok_or(sensei_model::model::tracker::ValidateError::BoardNotFound)
        }
        async fn fetch_snapshot(
            &self,
            _t: &dyn GetTransport,
            _board: &BoardScope,
            _prev: &sensei_model::model::tracker::PrevState,
        ) -> Result<sensei_model::model::tracker::Snapshot, TrackerError> {
            use sensei_model::model::tracker::sprint::SprintState;
            use sensei_model::model::tracker::{Snapshot, SprintRow, TaskRow};
            let task = |id: &str, key: &str, scope: &str| TaskRow {
                external_id: id.into(),
                key: key.into(),
                scope: Some(scope.into()),
                summary: None,
                issue_type: None,
                status: Some("opened".into()),
                assignee: None,
                ..Default::default()
            };
            let iteration = |id: &str, seq: i64, state| SprintRow {
                external_id: id.into(),
                seq,
                name: format!("Iteration {seq}"),
                state,
                start_at: None,
                end_at: None,
                complete_at: None,
            };
            Ok(Snapshot {
                board_name: Some("Group board".into()),
                sprints: vec![iteration("gid://iteration/7", 7, SprintState::Active)],
                tasks: vec![
                    task("gid://issue/1", "#12", &self.scopes[0]),
                    task("gid://issue/2", "#12", &self.scopes[1]),
                ],
                members: vec![("gid://iteration/7".into(), Some(vec!["gid://issue/1".into()]))],
                points_field: None,
                params_extra: self.params_extra.clone(),
            })
        }
        /// `#N` in a prompt, for the task of that key whose scope is the session's repo.
        fn match_links(
            &self,
            session: &sensei_model::model::tracker::SessionText,
            known: &[sensei_model::model::tracker::KnownTask],
        ) -> Vec<sensei_model::model::tracker::Link> {
            known
                .iter()
                .filter(|k| k.scope.is_some() && k.scope == session.repo_key)
                .filter_map(|k| {
                    let n: usize = session.prompts.iter().map(|p| p.matches(&k.key).count()).sum();
                    (n > 0).then(|| sensei_model::model::tracker::Link {
                        session_id: session.session_id,
                        task_external_id: k.external_id.clone(),
                        source: sensei_model::model::tracker::LinkSource::Prompt,
                        matched_key: k.key.clone(),
                        mentions: n as u32,
                    })
                })
                .collect()
        }
        fn unknown_keys(
            &self,
            _session: &sensei_model::model::tracker::SessionText,
            _known: &[sensei_model::model::tracker::KnownTask],
        ) -> Vec<String> {
            Vec::new()
        }
        async fn fetch_tasks(
            &self,
            _t: &dyn GetTransport,
            _board: &BoardScope,
            _keys: &[String],
        ) -> Result<sensei_model::model::tracker::Discovered, TrackerError> {
            Ok(Default::default())
        }
    }

    /// A scripted Jira board served over [`GetTransport`]: responses keyed by
    /// `(path, startAt)`, with failure injection and a call log. Shapes follow the
    /// spec's assumed Agile REST format (claim C11 — reconciled by the F1.1 fixture).
    pub struct FakeBoard {
        pages: HashMap<(String, u32), serde_json::Value>,
        failures: HashMap<(String, Option<u32>), TrackerError>,
        calls: Mutex<Vec<String>>,
        on_call: Option<Hook>,
        delay: Option<std::time::Duration>,
        /// Board-scoped searches (R11), keyed by the exact `jql`; an unknown one
        /// finds nothing.
        jql: HashMap<String, Result<serde_json::Value, TrackerError>>,
        jql_calls: Mutex<Vec<String>>,
        /// Every call's path and query, in order.
        queried: Mutex<Vec<(String, Query)>>,
    }

    /// The labels of `database/ddl/enum/sensei/<name>.ddl`, in declared order.
    pub fn ddl_enum_labels(name: &str) -> Vec<String> {
        let path =
            format!("{}/../../database/ddl/enum/sensei/{name}.ddl", env!("CARGO_MANIFEST_DIR"));
        let ddl = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let body = ddl
            .split_once("as enum (")
            .and_then(|(_, rest)| rest.split_once(");"))
            .map(|(body, _)| body)
            .expect("an `as enum ( ... );` block");
        body.lines()
            .filter_map(|l| {
                let l = l.trim_start_matches([',', ' ']);
                l.strip_prefix('\'').and_then(|r| r.split('\'').next()).map(String::from)
            })
            .collect()
    }

    /// The column names of `create table … <table> ( … );`, in declared order.
    pub fn ddl_columns(ddl: &str, table: &str) -> Vec<String> {
        let start = format!("create table if not exists {table} (");
        let body = ddl
            .split_once(&start)
            .and_then(|(_, rest)| rest.split_once("\n);"))
            .map(|(body, _)| body)
            .unwrap_or_else(|| panic!("no `{start}` block"));
        body.lines()
            .map(|l| l.trim_start_matches([',', ' ']))
            .filter(|l| {
                !l.is_empty()
                    && !l.starts_with("--")
                    && !l.starts_with("unique")
                    && !l.starts_with("primary key (")
                    && !l.starts_with("check ")
                    && !l.starts_with("check(")
            })
            .filter_map(|l| l.split_whitespace().next().map(String::from))
            .collect()
    }

    /// The column names `database/design.dbml` lists for `sensei.<table>`, in order.
    pub fn dbml_columns(dbml: &str, table: &str) -> Vec<String> {
        let start = format!("Table \"sensei\".\"{table}\" {{\n");
        let body = dbml
            .split_once(&start)
            .map(|(_, rest)| rest.split("\n}").next().unwrap_or(""))
            .unwrap_or_else(|| panic!("no `{start}` block"));
        body.lines()
            .take_while(|l| {
                !l.trim_start().starts_with("indexes") && !l.trim_start().starts_with("Note")
            })
            .filter_map(|l| {
                l.strip_prefix("  \"").and_then(|r| r.split('"').next()).map(String::from)
            })
            .collect()
    }

    /// Drop `fields.assignee` from every issue unless the request's `fields` asks
    /// for it, as Jira does — so a read that forgets to ask sees no assignee.
    fn honour_fields(mut body: serde_json::Value, query: &[(&str, String)]) -> serde_json::Value {
        let asked = query
            .iter()
            .any(|(k, v)| *k == "fields" && v.split(',').any(|f| f.trim() == "assignee"));
        if !asked && let Some(issues) = body.get_mut("issues").and_then(|i| i.as_array_mut()) {
            for issue in issues {
                if let Some(fields) = issue.get_mut("fields").and_then(|f| f.as_object_mut()) {
                    fields.remove("assignee");
                }
            }
        }
        body
    }

    /// Runs on every call, before the response — e.g. to delete the tracker
    /// mid-fetch, or to inspect the pool while a fetch is in flight.
    pub type Hook = Box<
        dyn Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            + Send
            + Sync,
    >;

    impl FakeBoard {
        pub fn empty() -> Self {
            FakeBoard {
                pages: HashMap::new(),
                failures: HashMap::new(),
                calls: Mutex::new(vec![]),
                on_call: None,
                delay: None,
                jql: HashMap::new(),
                jql_calls: Mutex::new(vec![]),
                queried: Mutex::new(vec![]),
            }
        }
        /// Answer a board-scoped search for this exact `jql` with these issues.
        pub fn with_jql(mut self, jql: &str, issues: serde_json::Value) -> Self {
            self.jql.insert(
                jql.into(),
                Ok(serde_json::json!({"startAt": 0, "total": 0, "issues": issues})),
            );
            self
        }
        /// Fail a board-scoped search for this exact `jql`.
        pub fn fail_jql(mut self, jql: &str, e: TrackerError) -> Self {
            self.jql.insert(jql.into(), Err(e));
            self
        }
        /// Every `jql` asked, in order.
        /// Every path asked, in order.
        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        /// The query of the last call to `path`.
        pub fn query_of(&self, path: &str) -> Option<Vec<(String, String)>> {
            self.queried
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(p, _)| p == path)
                .map(|(_, q)| q.clone())
        }

        pub fn jql_calls(&self) -> Vec<String> {
            self.jql_calls.lock().unwrap().clone()
        }
        pub fn with(mut self, path: &str, start_at: u32, body: serde_json::Value) -> Self {
            self.pages.insert((path.into(), start_at), body);
            self
        }
        pub fn fail(mut self, path: &str, e: TrackerError) -> Self {
            self.failures.insert((path.into(), None), e);
            self
        }
        /// Fail the `n`th page (1-based, in startAt order) of a listing.
        pub fn fail_page(mut self, path: &str, n: u32, e: TrackerError) -> Self {
            let mut starts: Vec<u32> =
                self.pages.keys().filter(|(p, _)| p == path).map(|(_, s)| *s).collect();
            starts.sort_unstable();
            self.failures.insert((path.into(), Some(starts[(n - 1) as usize])), e);
            self
        }
        pub fn on_call(mut self, hook: Hook) -> Self {
            self.on_call = Some(hook);
            self
        }
        pub fn delay(mut self, d: std::time::Duration) -> Self {
            self.delay = Some(d);
            self
        }
        pub fn was_called(&self, path: &str) -> bool {
            self.calls.lock().unwrap().iter().any(|c| c == path)
        }

        /// Board 42 of project AUTH: sprints 100 (closed) and 101 (active), three
        /// issues over two pages; 10001 in sprint 100, 10002 + 10003 in sprint 101.
        /// Another board on this site, with no sprints and no issues: it connects
        /// and syncs cleanly beside board 42.
        pub fn with_board(self, id: u32, name: &str) -> Self {
            use serde_json::json;
            self.with(
                &format!("/rest/agile/1.0/board/{id}"),
                0,
                json!({"id": id, "name": name, "location": {"projectKey": "AUTH"}}),
            )
            .with(
                &format!("/rest/agile/1.0/board/{id}/sprint"),
                0,
                json!({"startAt": 0, "isLast": true, "values": []}),
            )
            .with(
                &format!("/rest/agile/1.0/board/{id}/issue"),
                0,
                json!({"startAt": 0, "total": 0, "issues": []}),
            )
        }

        pub fn standard() -> Self {
            use serde_json::json;
            let issue = |id: &str, key: &str| {
                json!({"id": id, "key": key, "fields": {
                    "summary": format!("summary {key}"),
                    "issuetype": {"name": "Story"}, "status": {"name": "To Do"}}})
            };
            FakeBoard::empty()
                .with("/rest/api/3/myself", 0, json!({"accountId": "A1", "accountType": "atlassian", "emailAddress": "dev@example.com"}))
                .with("/rest/agile/1.0/board/42", 0, json!({"id": 42, "name": "AUTH Scrum", "location": {"projectKey": "AUTH"}}))
                .with("/rest/agile/1.0/board/42/sprint", 0, json!({"startAt": 0, "isLast": true, "values": [
                    {"id": 100, "name": "Sprint 1", "state": "closed",
                     "startDate": "2026-09-01T00:00:00.000Z", "endDate": "2026-09-15T00:00:00.000Z",
                     "completeDate": "2026-09-15T10:00:00.000Z"},
                    {"id": 101, "name": "Sprint 2", "state": "active",
                     "startDate": "2026-10-01T00:00:00.000Z", "endDate": "2026-10-15T00:00:00.000Z"}]}))
                .with("/rest/agile/1.0/board/42/issue", 0, json!({"startAt": 0, "maxResults": 2, "total": 3,
                    "issues": [issue("10001", "auth-1"), issue("10002", "AUTH-2")]}))
                .with("/rest/agile/1.0/board/42/issue", 2, json!({"startAt": 2, "maxResults": 2, "total": 3,
                    "issues": [issue("10003", "AUTH-3")]}))
                .with("/rest/agile/1.0/board/42/sprint/100/issue", 0, json!({"startAt": 0, "total": 1,
                    "issues": [issue("10001", "AUTH-1")]}))
                .with("/rest/agile/1.0/board/42/sprint/101/issue", 0, json!({"startAt": 0, "total": 2,
                    "issues": [issue("10002", "AUTH-2"), issue("10003", "AUTH-3")]}))
        }
    }

    #[async_trait::async_trait]
    impl GetTransport for FakeBoard {
        async fn get_json(
            &self,
            path: &str,
            query: &[(&str, String)],
        ) -> Result<serde_json::Value, TrackerError> {
            self.calls.lock().unwrap().push(path.to_string());
            self.queried.lock().unwrap().push((
                path.to_string(),
                query.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            ));
            if let Some(hook) = &self.on_call {
                hook(path.to_string()).await;
            }
            if let Some(d) = self.delay {
                tokio::time::sleep(d).await;
            }
            if let Some((_, jql)) = query.iter().find(|(k, _)| *k == "jql") {
                self.jql_calls.lock().unwrap().push(jql.clone());
                return self
                    .jql
                    .get(jql)
                    .cloned()
                    .unwrap_or_else(|| {
                        Ok(serde_json::json!({"startAt": 0, "total": 0, "issues": []}))
                    })
                    .map(|b| honour_fields(b, query));
            }
            let start: u32 = query
                .iter()
                .find(|(k, _)| *k == "startAt")
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            if let Some(e) = self
                .failures
                .get(&(path.to_string(), None))
                .or(self.failures.get(&(path.to_string(), Some(start))))
            {
                return Err(*e);
            }
            self.pages
                .get(&(path.to_string(), start))
                .cloned()
                .map(|b| honour_fields(b, query))
                .ok_or(TrackerError::NotFound)
        }
    }

    /// A request's query, as recorded.
    pub type Query = Vec<(String, String)>;
    /// Scripted `(status, Retry-After)` replies, consumed in order.
    type Replies = std::collections::VecDeque<(u16, Option<String>)>;

    /// One write the recording backend received.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Sent {
        pub method: WriteMethod,
        pub path: String,
        pub query: Vec<(String, String)>,
        pub body: serde_json::Value,
    }

    /// A scripted write backend (spec W10): a [`RawWrite`](crate::tracker::transport::RawWrite)
    /// with a call log, so the real `PolicyTransport` (429 loop, `Retry-After`)
    /// sits in front of it. Unscripted, a POST answers 201 with a fresh `id` and a
    /// PUT answers 204.
    #[derive(Default)]
    pub struct RecordingWrites {
        sent: Mutex<Vec<Sent>>,
        script: Mutex<Vec<(WriteMethod, String, Replies)>>,
        next_id: std::sync::atomic::AtomicU32,
        on_send: Option<Hook>,
        delay: Option<std::time::Duration>,
        /// Created ids as JSON numbers, as GitLab and GitHub return them (Jira: strings).
        numeric_ids: bool,
    }

    impl RecordingWrites {
        /// Answer creates with a numeric `id`, as a forge does.
        pub fn forge_ids(mut self) -> Self {
            self.numeric_ids = true;
            self
        }
        /// Answer the next `times` sends of `method` to `path` with `status`.
        pub fn respond(self, method: WriteMethod, path: &str, status: u16, times: usize) -> Self {
            self.respond_after(method, path, status, None, times)
        }
        /// [`respond`](Self::respond) with a `Retry-After` header.
        pub fn respond_after(
            self,
            method: WriteMethod,
            path: &str,
            status: u16,
            retry_after: Option<&str>,
            times: usize,
        ) -> Self {
            let q = (0..times).map(|_| (status, retry_after.map(String::from))).collect();
            self.script.lock().unwrap().push((method, path.into(), q));
            self
        }
        /// Runs on every send, before the response.
        pub fn on_send(mut self, hook: Hook) -> Self {
            self.on_send = Some(hook);
            self
        }
        pub fn delay(mut self, d: std::time::Duration) -> Self {
            self.delay = Some(d);
            self
        }
        pub fn sent(&self) -> Vec<Sent> {
            self.sent.lock().unwrap().clone()
        }
        pub fn count(&self, method: WriteMethod) -> usize {
            self.sent.lock().unwrap().iter().filter(|s| s.method == method).count()
        }
    }

    #[async_trait::async_trait]
    impl crate::tracker::transport::RawWrite for RecordingWrites {
        async fn send(
            &self,
            method: WriteMethod,
            path: &str,
            query: &[(&str, String)],
            body: &[u8],
        ) -> Result<crate::tracker::transport::RawResponse, ()> {
            self.sent.lock().unwrap().push(Sent {
                method,
                path: path.into(),
                query: query.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
                body: serde_json::from_slice(body).unwrap_or(serde_json::Value::Null),
            });
            if let Some(hook) = &self.on_send {
                hook(path.to_string()).await;
            }
            if let Some(d) = self.delay {
                tokio::time::sleep(d).await;
            }
            let scripted = self
                .script
                .lock()
                .unwrap()
                .iter_mut()
                .find(|(m, p, q)| *m == method && p == path && !q.is_empty())
                .and_then(|(_, _, q)| q.pop_front());
            let raw = |status, retry_after, body: String| crate::tracker::transport::RawResponse {
                status,
                retry_after,
                rate_exhausted: false,
                body: body.into_bytes(),
            };
            Ok(match (scripted, method) {
                (Some((status, retry_after)), _) => raw(status, retry_after, String::new()),
                (None, WriteMethod::Post) => {
                    let id = 20000 + self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if self.numeric_ids {
                        raw(201, None, format!(r#"{{"id":{id}}}"#))
                    } else {
                        raw(201, None, format!(r#"{{"id":"{id}"}}"#))
                    }
                }
                (None, WriteMethod::Put | WriteMethod::Patch) => raw(204, None, String::new()),
            })
        }
    }

    /// A board issue as Jira returns it, assigned to `assignee` (`None` = unassigned).
    pub fn assigned_issue(id: &str, key: &str, assignee: Option<&str>) -> serde_json::Value {
        serde_json::json!({"id": id, "key": key, "fields": {
            "summary": format!("summary {key}"),
            "issuetype": {"name": "Story"}, "status": {"name": "To Do"},
            "assignee": assignee.map(|a| serde_json::json!({"accountId": a, "displayName": "Someone"}))}})
    }

    impl FakeBoard {
        /// The standard board (owner `A1`) with its three issues assigned as given,
        /// in order AUTH-1, AUTH-2, AUTH-3.
        pub fn with_assignees(self, assignees: [Option<&str>; 3]) -> Self {
            use serde_json::json;
            let [a1, a2, a3] = assignees;
            self.with("/rest/agile/1.0/board/42/issue", 0, json!({"startAt": 0, "maxResults": 2, "total": 3,
                "issues": [assigned_issue("10001", "auth-1", a1), assigned_issue("10002", "AUTH-2", a2)]}))
                .with("/rest/agile/1.0/board/42/issue", 2, json!({"startAt": 2, "maxResults": 2, "total": 3,
                    "issues": [assigned_issue("10003", "AUTH-3", a3)]}))
        }
        /// Write-back reads (W5) for the standard board's three issues: each has no
        /// comments yet and still exists.
        pub fn with_comment_reads(self) -> Self {
            use serde_json::json;
            ["10001", "10002", "10003"].into_iter().fold(self, |b, id| {
                b.with(&format!("/rest/api/3/issue/{id}/comment"), 0, json!({"comments": []})).with(
                    &format!("/rest/api/3/issue/{id}"),
                    0,
                    json!({"id": id}),
                )
            })
        }
        /// The standard board whose `/myself` answers `body`.
        pub fn with_myself(self, body: serde_json::Value) -> Self {
            self.with("/rest/api/3/myself", 0, body)
        }
        /// How many times `/myself` was asked.
        pub fn myself_calls(&self) -> usize {
            self.calls().iter().filter(|c| *c == "/rest/api/3/myself").count()
        }
    }

    /// `(owner_ref, owner_state, owner_error)` of a tracker row.
    pub async fn owner_of(
        pg: &sensei_store::pg_store::PgStore,
        t: uuid::Uuid,
    ) -> (Option<String>, Option<String>, Option<String>) {
        sqlx_core::query_as::query_as(
            "SELECT owner_ref, owner_state::text, owner_error::text FROM sensei.trackers WHERE id = $1",
        )
        .bind(t)
        .fetch_one(pg.pool())
        .await
        .unwrap()
    }

    /// Forget a tracker's owner, as a tracker connected before owners has none.
    pub async fn forget_owner(pg: &sensei_store::pg_store::PgStore, t: uuid::Uuid) {
        sqlx_core::query::query(
            "UPDATE sensei.trackers SET owner_ref = NULL, owner_state = NULL, owner_error = NULL WHERE id = $1",
        )
        .bind(t)
        .execute(pg.pool())
        .await
        .unwrap();
    }

    /// `(external_id, assigned_to_me)` of every ticket of a tracker, by external id.
    pub async fn assigned(
        pg: &sensei_store::pg_store::PgStore,
        t: uuid::Uuid,
    ) -> Vec<(String, Option<bool>)> {
        sqlx_core::query_as::query_as(
            "SELECT external_id, assigned_to_me FROM sensei.tracker_tasks WHERE tracker_id = $1 ORDER BY 1",
        )
        .bind(t)
        .fetch_all(pg.pool())
        .await
        .unwrap()
    }

    /// Rows of any `sensei` table whose text contains `needle` — proves a value
    /// was never persisted anywhere.
    pub async fn rows_containing(
        pg: &sensei_store::pg_store::PgStore,
        needle: &str,
    ) -> Vec<String> {
        let tables: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT table_name::text FROM information_schema.tables
              WHERE table_schema = 'sensei' AND table_type = 'BASE TABLE' ORDER BY 1",
        )
        .fetch_all(pg.pool())
        .await
        .unwrap();
        let mut hits = vec![];
        for (table,) in tables {
            let (n,): (i64,) = sqlx_core::query_as::query_as(&format!(
                "SELECT count(*) FROM sensei.\"{table}\" r WHERE strpos(row_to_json(r)::text, $1) > 0"
            ))
            .bind(needle)
            .fetch_one(pg.pool())
            .await
            .unwrap();
            if n > 0 {
                hits.push(format!("{table}: {n}"));
            }
        }
        hits
    }

    /// A repository folder that belongs to workspace `p` (a fresh repository each call).
    pub async fn repo_in(pg: &sensei_store::pg_store::PgStore, p: uuid::Uuid) -> uuid::Uuid {
        let suffix = format!("trk-{}", uuid::Uuid::new_v4().simple());
        let folder = sensei_store::pg_store::test_support::create_test_folder(pg, &suffix).await;
        pg.set_folder_workspace(&folder, &p, "root", None).await.unwrap();
        folder
    }

    /// A session anchored at `repo_folder` with one transcript turn per branch and
    /// per prompt (the shape the ingest writes: turns keyed by `client_session_id`).
    pub async fn session_with(
        pg: &sensei_store::pg_store::PgStore,
        repo_folder: Option<uuid::Uuid>,
        branches: &[&str],
        prompts: &[&str],
    ) -> uuid::Uuid {
        let client = format!("trk-{}", uuid::Uuid::new_v4());
        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO activity.sessions (repo_folder_id, client_session_id, started_at)
             VALUES ($1, $2, now()) RETURNING id",
        )
        .bind(repo_folder)
        .bind(&client)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        let turns = branches
            .iter()
            .map(|b| (Some(*b), None))
            .chain(prompts.iter().map(|p| (None, Some(*p))));
        for (i, (branch, prompt)) in turns.enumerate() {
            sqlx_core::query::query(
                "INSERT INTO activity.transcript_turns
                        (source, session_id, family, turn_index, git_branch, user_text, assistant_text)
                 VALUES ('claude_code', $1, 'claude', $2, $3, $4, 'AUTH-1 AUTH-2 AUTH-3')",
            )
            .bind(&client)
            .bind(i as i32)
            .bind(branch)
            .bind(prompt)
            .execute(pg.pool())
            .await
            .unwrap();
        }
        id
    }
}

#[cfg(test)]
mod seam_tests {
    use super::*;
    use sensei_model::model::tracker::*;

    #[test]
    fn every_kind_is_registered_and_round_trips() {
        for kind in [TrackerKind::Jira, TrackerKind::Gitlab, TrackerKind::Github] {
            assert_eq!(adapter_for_kind(kind).map(|a| a.kind()), Some(kind));
            assert_eq!(TrackerKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(TrackerKind::parse("azure_devops"), None, "no adapter, no kind");
        for kind in ["gitlab", "github"] {
            assert_eq!(
                capabilities_of_kind(kind),
                Ok(Capabilities { history: false, comment: true, fields: false })
            );
        }
    }

    #[test]
    fn every_registered_kind_is_a_label_of_the_ddl_enum() {
        let ddl = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../database/ddl/enum/sensei/tracker_kind.ddl"
        ))
        .unwrap();
        for a in adapters() {
            assert!(
                ddl.contains(&format!("'{}'", a.kind().as_str())),
                "{:?} missing from tracker_kind",
                a.kind()
            );
        }
        let dbml = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../database/design.dbml"
        ))
        .unwrap();
        let start = dbml.find("Enum \"sensei\".\"tracker_kind\"").expect("the dbml enum");
        let block = &dbml[start..start + dbml[start..].find('}').unwrap()];
        for a in adapters() {
            assert!(
                block.contains(&format!("\"{}\"", a.kind().as_str())),
                "dbml lacks {:?}",
                a.kind()
            );
        }
    }

    /// E14: on a database whose `tracker_kind` predates the GitLab and GitHub adapters,
    /// the apply/before hooks add both values in the DDL's order, and a second run is a
    /// no-op. Run against a type in a scratch schema, so the shared template is untouched.
    #[tokio::test]
    async fn the_upgrade_hooks_add_the_forge_kinds_to_an_existing_enum() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let schema = format!("zt_kind_{}", uuid::Uuid::new_v4().simple());
        let exec = |sql: String| {
            let pool = pg.pool().clone();
            async move { sqlx_core::raw_sql::raw_sql(&sql).execute(&pool).await.unwrap() }
        };
        exec(format!(
            "CREATE SCHEMA {schema}; CREATE TYPE {schema}.tracker_kind AS ENUM ('jira');"
        ))
        .await;
        let hook = |name: &str| {
            std::fs::read_to_string(format!(
                "{}/../../database/apply/before/{name}",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap()
            .replace("sensei.tracker_kind", &format!("{schema}.tracker_kind"))
        };
        for _ in 0..2 {
            for name in ["sensei_tracker_kind_gitlab.sql", "sensei_tracker_kind_github.sql"] {
                exec(hook(name)).await;
            }
        }
        let labels: Vec<String> = sqlx_core::query_scalar::query_scalar(&format!(
            "SELECT enumlabel::text FROM pg_enum WHERE enumtypid = '{schema}.tracker_kind'::regtype ORDER BY enumsortorder"
        ))
        .fetch_all(pg.pool())
        .await
        .unwrap();
        exec(format!("DROP SCHEMA {schema} CASCADE")).await;
        assert_eq!(labels, ["jira", "gitlab", "github"]);
    }

    /// tracker-forge-comment-writeback F7 / gate 10: on a database whose
    /// `tracker_writeback_status` predates `not_private`, the apply/before hook appends it
    /// after `error`, and a second run is a no-op.
    #[tokio::test]
    async fn the_upgrade_hook_appends_not_private_to_an_existing_status_enum() {
        let pg = sensei_store::pg_store::PgStore::test_store().await;
        let schema = format!("zt_wbs_{}", uuid::Uuid::new_v4().simple());
        let exec = |sql: String| {
            let pool = pg.pool().clone();
            async move { sqlx_core::raw_sql::raw_sql(&sql).execute(&pool).await.unwrap() }
        };
        exec(format!(
            "CREATE SCHEMA {schema}; CREATE TYPE {schema}.tracker_writeback_status AS ENUM \
             ('ok', 'forbidden', 'field_invalid', 'comment_removed', 'not_found', 'rate_limited', 'error');"
        ))
        .await;
        let hook = std::fs::read_to_string(format!(
            "{}/../../database/apply/before/sensei_tracker_writeback_status_not_private.sql",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
        .replace("sensei.tracker_writeback_status", &format!("{schema}.tracker_writeback_status"));
        exec(hook.clone()).await;
        exec(hook).await;
        let labels: Vec<String> = sqlx_core::query_scalar::query_scalar(&format!(
            "SELECT enumlabel::text FROM pg_enum WHERE enumtypid = '{schema}.tracker_writeback_status'::regtype ORDER BY enumsortorder"
        ))
        .fetch_all(pg.pool())
        .await
        .unwrap();
        exec(format!("DROP SCHEMA {schema} CASCADE")).await;
        let want: Vec<&str> =
            crate::tracker::writeback::WritebackStatus::ALL.iter().map(|w| w.as_str()).collect();
        assert_eq!(labels, want);
        assert_eq!(want.last(), Some(&"not_private"));
    }

    /// The hook is registered, or dbd never runs it on an upgraded install.
    #[test]
    fn the_not_private_hook_is_registered_before_apply() {
        let yaml = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../database/design.yaml"
        ))
        .unwrap();
        assert!(yaml.contains("- apply/before/sensei_tracker_writeback_status_not_private.sql"));
    }

    #[test]
    fn tracker_levels_are_exactly_the_ddl_enum_labels() {
        let labels = test_support::ddl_enum_labels("tracker_level");
        let ours: Vec<&str> = TrackerLevel::ALL.iter().map(|l| l.as_str()).collect();
        assert_eq!(labels, ours);
        for l in TrackerLevel::ALL {
            assert_eq!(TrackerLevel::parse(l.as_str()), Some(l));
        }
        assert_eq!(TrackerLevel::parse("portfolio"), None);
    }

    #[test]
    fn api_token_debug_is_redacted() {
        assert_eq!(format!("{:?}", ApiToken("SENTINEL-TOKEN-XYZ".into())), "ApiToken(***)");
    }
}
