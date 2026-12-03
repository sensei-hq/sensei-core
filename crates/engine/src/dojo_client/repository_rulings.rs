//! The person's repository rulings, and their sync election — the two dōjō calls
//! behind the app's sync toggle (WP8, D46).
//!
//!   GET   /v1/you/repositories           every repository the person can see, as
//!                                        `dojo.all_my_repositories` rules on it
//!                                        (`elected`, `sync_enabled`, `configurable_by_me`, …)
//!   PATCH /v1/you/repositories/election  `{repo_key, elected}` — choose whether one syncs
//!
//! The dōjō decides who may change what; the daemon carries the click and the
//! answer. Unlike the sync cycle's calls (`user_plane::send`, which folds every
//! failure into one string), the status is kept here: the app has to tell "sign in
//! again" (401) from "not yours to change" (403) from "the dōjō does not know this
//! repository" (404) from "the dōjō cannot decide it yet" (409) from an outage.

use super::user_plane::{HttpUserPlane, endpoint};

/// What the dōjō answered an election.
#[derive(Debug, Clone, PartialEq)]
pub enum ElectionOutcome {
    /// Recorded: the dōjō's own answer (`elected`, `sync_enabled`, …).
    Recorded(serde_json::Value),
    /// 403 — not this person's to change (an organisation's repository, and not
    /// its admin): the dōjō's reason.
    Refused(String),
    /// 404 — the dōjō does not know the repository (not registered there).
    NotRegistered(String),
    /// 409 — the dōjō cannot decide it yet (no authority: its forge visibility is
    /// not captured): the dōjō's reason.
    NotDecidable(String),
    /// 401 — the dōjō rejected the person's session: sign in again.
    SessionRejected(String),
    /// The dōjō could not be asked, or failed: the reason.
    Unavailable(String),
}

/// Why the dōjō's rulings could not be read.
#[derive(Debug, Clone, PartialEq)]
pub enum ListFailure {
    /// 401 — sign in again.
    SessionRejected(String),
    /// Anything else, with the reason.
    Unavailable(String),
}

/// The two calls, behind a trait so a test can script the dōjō.
#[allow(clippy::double_must_use)] // see `user_plane::UserPlane`: the attribute is async_trait's
#[async_trait::async_trait]
pub trait RepositoryPlane: Send + Sync {
    /// The person's repositories as the dōjō rules on them.
    async fn list(&self, token: &str) -> Result<Vec<serde_json::Value>, ListFailure>;
    /// Record one election.
    async fn set_election(&self, token: &str, repo_key: &str, elected: bool) -> ElectionOutcome;
}

/// The dōjō's own reason: `apiError` answers `{"error": "<reason>"}`.
fn reason_of(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let reason = v.get("error")?.as_str()?.trim();
    (!reason.is_empty()).then(|| reason.to_string())
}

/// The reason, or one that names the status — a refusal is never reasonless.
fn reason_or_status(status: u16, body: &str) -> String {
    reason_of(body).unwrap_or_else(|| format!("the dōjō answered {status} without a reason"))
}

/// The dōjō's HTTP status and body, as an election outcome.
///
/// A 404 counts as "not registered" only when the dōjō said so in its own
/// shape: a bare 404 (a dōjō without the route, a proxy) proves nothing about
/// the repository and is an outage.
pub fn classify_election(status: u16, body: &str) -> ElectionOutcome {
    match status {
        200..=299 => match serde_json::from_str::<serde_json::Value>(body) {
            Ok(v @ serde_json::Value::Object(_)) => ElectionOutcome::Recorded(v),
            Ok(_) => ElectionOutcome::Unavailable(format!(
                "the dōjō answered the election with something other than an object: {body}"
            )),
            Err(e) => ElectionOutcome::Unavailable(format!(
                "the dōjō returned an unreadable election: {e} — body: {body}"
            )),
        },
        401 => ElectionOutcome::SessionRejected(reason_or_status(status, body)),
        403 => ElectionOutcome::Refused(reason_or_status(status, body)),
        404 => match reason_of(body) {
            Some(r) => ElectionOutcome::NotRegistered(r),
            None => ElectionOutcome::Unavailable(format!(
                "the dōjō returned 404 for the election: {body}"
            )),
        },
        409 => ElectionOutcome::NotDecidable(reason_or_status(status, body)),
        _ => ElectionOutcome::Unavailable(format!(
            "the dōjō returned {status} for the election: {body}"
        )),
    }
}

/// The `GET /v1/you/repositories` envelope. `repositories` is NOT defaulted: an
/// answer without it is a shape we do not know, never an empty list.
#[derive(serde::Deserialize)]
struct Listed {
    repositories: Vec<serde_json::Value>,
}

/// The dōjō's HTTP status and body, as the person's repository rulings.
pub fn classify_list(status: u16, body: &str) -> Result<Vec<serde_json::Value>, ListFailure> {
    match status {
        200..=299 => serde_json::from_str::<Listed>(body).map(|l| l.repositories).map_err(|e| {
            ListFailure::Unavailable(format!(
                "the dōjō returned an unreadable repository list: {e} — body: {body}"
            ))
        }),
        401 => Err(ListFailure::SessionRejected(reason_or_status(status, body))),
        _ => Err(ListFailure::Unavailable(format!(
            "the dōjō returned {status} for the repository list: {body}"
        ))),
    }
}

/// The election request: `PATCH {dojo_url}/v1/you/repositories/election`, the
/// person's bearer on this request only. The key travels in the body: it holds
/// slashes, and the dōjō's route reads it from there.
pub fn election_request(
    client: &reqwest::Client,
    dojo_url: &str,
    token: &str,
    repo_key: &str,
    elected: bool,
) -> reqwest::Result<reqwest::Request> {
    client
        .patch(endpoint(dojo_url, "repositories/election"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "repo_key": repo_key, "elected": elected }))
        .build()
}

/// The rulings request: `GET {dojo_url}/v1/you/repositories`, the person's bearer
/// on this request only.
pub fn list_request(
    client: &reqwest::Client,
    dojo_url: &str,
    token: &str,
) -> reqwest::Result<reqwest::Request> {
    client.get(endpoint(dojo_url, "repositories")).bearer_auth(token).build()
}

/// Send `req` and keep the status: `Err` only when there is no answer to read.
async fn execute(
    client: &reqwest::Client,
    req: reqwest::Result<reqwest::Request>,
    what: &str,
) -> Result<(u16, String), String> {
    let req = req.map_err(|e| format!("could not build the {what} request: {e}"))?;
    let r = client
        .execute(req)
        .await
        .map_err(|e| format!("could not reach dōjō for the {what}: {e}"))?;
    let status = r.status().as_u16();
    let text = r
        .text()
        .await
        .map_err(|e| format!("could not read the dōjō's answer to the {what}: {e}"))?;
    Ok((status, text))
}

#[allow(clippy::double_must_use)] // see `user_plane::UserPlane`: the attribute is async_trait's
#[async_trait::async_trait]
impl RepositoryPlane for HttpUserPlane {
    async fn list(&self, token: &str) -> Result<Vec<serde_json::Value>, ListFailure> {
        let client = crate::http::http_client();
        let req = list_request(&client, &self.dojo_url, token);
        let (status, text) =
            execute(&client, req, "repository list").await.map_err(ListFailure::Unavailable)?;
        classify_list(status, &text)
    }

    async fn set_election(&self, token: &str, repo_key: &str, elected: bool) -> ElectionOutcome {
        let client = crate::http::http_client();
        let req = election_request(&client, &self.dojo_url, token, repo_key, elected);
        match execute(&client, req, "election").await {
            Ok((status, text)) => classify_election(status, &text),
            Err(e) => ElectionOutcome::Unavailable(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dōjō's status decides the outcome; the body's reason is carried, and a
    /// refusal is never reasonless.
    #[test]
    fn the_dojo_s_status_decides_the_election_outcome() {
        let ok = classify_election(200, r#"{"repo_key":"k","elected":true,"sync_enabled":true}"#);
        assert_eq!(
            ok,
            ElectionOutcome::Recorded(
                serde_json::json!({"repo_key":"k","elected":true,"sync_enabled":true})
            )
        );
        assert_eq!(
            classify_election(403, r#"{"error":"only an admin may change this"}"#),
            ElectionOutcome::Refused("only an admin may change this".into())
        );
        match classify_election(403, "{}") {
            ElectionOutcome::Refused(r) => {
                assert!(!r.trim().is_empty(), "a refusal carries a reason")
            }
            other => panic!("403 is a refusal, got {other:?}"),
        }
        assert_eq!(
            classify_election(404, r#"{"error":"unknown repository"}"#),
            ElectionOutcome::NotRegistered("unknown repository".into())
        );
        assert_eq!(
            classify_election(409, r#"{"error":"k has no authority yet: not captured"}"#),
            ElectionOutcome::NotDecidable("k has no authority yet: not captured".into())
        );
        assert_eq!(
            classify_election(401, r#"{"error":"token expired"}"#),
            ElectionOutcome::SessionRejected("token expired".into())
        );
        assert!(matches!(classify_election(500, "boom"), ElectionOutcome::Unavailable(_)));
        assert!(
            matches!(classify_election(200, "not json"), ElectionOutcome::Unavailable(_)),
            "an unreadable 200 is not a recorded election"
        );
        assert!(
            matches!(classify_election(200, "[1]"), ElectionOutcome::Unavailable(_)),
            "a 200 that is not an election object is not a recorded election"
        );
    }

    /// The rulings read: the dōjō's `{repositories}` as given; a rejected session
    /// is a sign-in failure; anything else, or a body it cannot read, is unavailable.
    #[test]
    fn the_dojo_s_status_decides_the_rulings_read() {
        let rows = serde_json::json!([{"repo_key": "k", "elected": true, "sync_enabled": true, "configurable_by_me": true}]);
        assert_eq!(
            classify_list(200, &serde_json::json!({ "repositories": rows }).to_string()),
            Ok(rows.as_array().unwrap().clone())
        );
        assert_eq!(
            classify_list(200, r#"{"repositories":[]}"#),
            Ok(vec![]),
            "a genuinely empty list is empty"
        );
        assert_eq!(
            classify_list(401, r#"{"error":"token expired"}"#),
            Err(ListFailure::SessionRejected("token expired".into()))
        );
        assert!(matches!(classify_list(500, "boom"), Err(ListFailure::Unavailable(_))));
        assert!(
            matches!(classify_list(200, "{}"), Err(ListFailure::Unavailable(_))),
            "no list is not an empty list"
        );
        assert!(matches!(classify_list(200, "not json"), Err(ListFailure::Unavailable(_))));
    }

    /// The person's session goes to its own dōjō only (review r2 MED-2): the
    /// requests address `{dojo_url}/v1/you/repositories[/election]` and carry the
    /// bearer, with the election's body exactly `{repo_key, elected}`.
    #[test]
    fn the_requests_go_to_the_person_s_own_dojo_with_their_bearer() {
        let client = reqwest::Client::new();
        let r = election_request(
            &client,
            "https://dojo.example",
            "TOKEN",
            "github.com/me/notes",
            false,
        )
        .unwrap();
        assert_eq!(r.method(), reqwest::Method::PATCH);
        assert_eq!(r.url().as_str(), "https://dojo.example/v1/you/repositories/election");
        assert_eq!(r.headers().get("authorization").unwrap(), "Bearer TOKEN");
        let body: serde_json::Value =
            serde_json::from_slice(r.body().and_then(|b| b.as_bytes()).expect("a JSON body"))
                .unwrap();
        assert_eq!(body, serde_json::json!({"repo_key": "github.com/me/notes", "elected": false}));

        let l = list_request(&client, "https://dojo.example", "TOKEN").unwrap();
        assert_eq!(l.method(), reqwest::Method::GET);
        assert_eq!(l.url().as_str(), "https://dojo.example/v1/you/repositories");
        assert_eq!(l.headers().get("authorization").unwrap(), "Bearer TOKEN");
    }
}
