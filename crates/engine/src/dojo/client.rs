//! Dōjō HTTP client seam.
//!
//! C4 establishes *where* a Dōjō connection points and *how* it authenticates;
//! it does NOT make live service calls — the artifact publish (C6) and pull (C7)
//! paths build on this seam. The client reuses the federation module's bounded
//! HTTP client ([`crate::federation::http_client`], DRY — same connect/total
//! timeout discipline). Its Bearer is the membership's [`TenantCredential`]: the
//! session of the persona the membership is bound to — the only credential the
//! dōjō accepts (#236 step 4).

use dojo_protocol::{ArtifactPullResponse, PublishArtifactResponse, PublishedArtifact};
use sensei_store::pg_store::DojoMembership;

/// A resolved endpoint for talking to one Dōjō membership: the registry base +
/// tenant path plus the bounded HTTP client. The persona's access token is
/// minted on demand (never held in memory longer than a request), so calls
/// attach it per request via [`DojoClient::bearer`].
///
/// C4 established construction/auth resolution; C6 adds [`DojoClient::publish_artifact`]
/// (the upstream contribute POST). The pull path (C7) builds on the same seam.
pub struct DojoClient {
    /// The full membership URL (`registry_url` + tenant path), no trailing slash.
    /// Retained for C7's pull path; the artifact endpoint is built from
    /// `registry_url` + `tenant_key` (the service mounts `/v1/t/{tenant_key}/…`
    /// at the registry root, not under the tenant path).
    base_url: String,
    /// The registry base URL (no trailing slash) — the service root.
    registry_url: String,
    /// The `<origin>/<org>[/<dojo>]` discovery path of the destination tenant.
    tenant_key: String,
    credential: TenantCredential,
    http: reqwest::Client,
}

/// What a membership's tenant calls present: the person's session, the only
/// credential the dōjō accepts (#236 step 4,
/// docs/spec/dojo/access-matrix.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TenantCredential {
    /// The persona's session from its Keychain slot — the live one, reused
    /// while current ([`crate::dojo_client::live_session::live_session`]).
    Session { slot: String },
    /// Bound to a persona that is signed out. Presents nothing.
    SignedOut { persona_id: uuid::Uuid },
    /// No signed-in persona has claimed this membership. Presents nothing: it
    /// joins a persona when that persona's sync lists it.
    Unbound,
    /// Bound to a signed-in persona, but the membership's registry is not the
    /// current dōjō: presents nothing (sync-hardening M1). `session_registry`
    /// is the ambient dōjō the session is for — `of()` never sees the
    /// credential, so the minted-vs-ambient half of the check lives in
    /// `live_session`, and a token reaches a membership only when
    /// membership == ambient == minted.
    ForeignRegistry { membership_registry: String, session_registry: String },
    /// A test's fixed bearer — see [`test_bearers`].
    #[cfg(any(test, feature = "test-support"))]
    Fixed { bearer: String },
}

impl TenantCredential {
    pub fn of(m: &DojoMembership) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(bearer) = test_bearers::get(&m.id) {
            return TenantCredential::Fixed { bearer };
        }
        match &m.persona {
            Some(p) => match &p.session_slot {
                Some(slot) => {
                    // Pure: the membership's registry against the ambient
                    // dōjō, no Keychain read (F-D). A session minted elsewhere
                    // is refused later, at presentation, by `live_session`.
                    let ambient = crate::dojo_client::settings::dojo_url();
                    if crate::dojo_client::settings::same_registry(&m.registry_url, &ambient) {
                        TenantCredential::Session { slot: slot.clone() }
                    } else {
                        TenantCredential::ForeignRegistry {
                            membership_registry: m.registry_url.clone(),
                            session_registry: ambient,
                        }
                    }
                }
                None => TenantCredential::SignedOut { persona_id: p.persona_id },
            },
            None => TenantCredential::Unbound,
        }
    }

    /// The Bearer for one call: the persona's live access token. A
    /// membership with no live session — signed out, or claimed by no persona —
    /// is [`DojoClientError::SignedOut`]; a dōjō that cannot be reached to
    /// refresh the session is a retryable network fault.
    pub async fn bearer(&self) -> Result<String, DojoClientError> {
        match self {
            TenantCredential::Session { slot } => {
                crate::dojo_client::live_session::live_access_token(slot).await.map_err(|e| {
                    if e.needs_sign_in() {
                        DojoClientError::SignedOut
                    } else {
                        DojoClientError::Network(format!("session refresh: {e:?}"))
                    }
                })
            }
            TenantCredential::SignedOut { .. } | TenantCredential::Unbound => {
                Err(DojoClientError::SignedOut)
            }
            TenantCredential::ForeignRegistry { membership_registry, session_registry } => {
                Err(DojoClientError::ForeignRegistry {
                    membership_registry: membership_registry.clone(),
                    session_registry: session_registry.clone(),
                })
            }
            #[cfg(any(test, feature = "test-support"))]
            TenantCredential::Fixed { bearer } => Ok(bearer.clone()),
        }
    }
}

/// Fixed bearers for tests, by membership id: [`TenantCredential::of`] presents
/// one when a test registered it, so an HTTP test needs no Keychain session.
#[cfg(any(test, feature = "test-support"))]
pub mod test_bearers {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static BEARERS: LazyLock<Mutex<HashMap<uuid::Uuid, String>>> = LazyLock::new(Default::default);

    pub fn set(membership: uuid::Uuid, bearer: &str) {
        BEARERS.lock().unwrap().insert(membership, bearer.to_string());
    }

    pub(super) fn get(membership: &uuid::Uuid) -> Option<String> {
        BEARERS.lock().unwrap().get(membership).cloned()
    }
}

/// A failed Dōjō service call. Graceful — never panics; the contribute path maps
/// this onto an outbox state (retryable → queued, permanent → error).
#[derive(Debug)]
pub enum DojoClientError {
    /// Transport failure (connect/timeout/reset) — retryable.
    Network(String),
    /// The service returned a non-success status.
    Status(u16),
    /// A 2xx response body could not be decoded.
    Decode(String),
    /// The membership has no live session — its persona must sign in (again),
    /// or no signed-in persona has claimed it. Nothing was sent.
    SignedOut,
    /// The membership's registry is not the dōjō the persona's session was
    /// minted for — the token is never presented there. Nothing was sent.
    ForeignRegistry { membership_registry: String, session_registry: String },
}

impl DojoClientError {
    /// Whether a replay could plausibly succeed. Network faults and 5xx are
    /// transient (→ `queued`); 4xx and undecodable 2xx are permanent (→ `error`).
    /// A `Decode` after a 2xx is treated as permanent so a possibly-succeeded
    /// publish is not blindly re-sent (the Dōjō dedups by signature regardless).
    pub fn is_retryable(&self) -> bool {
        match self {
            DojoClientError::Network(_) => true,
            DojoClientError::Status(code) => (500..=599).contains(code),
            DojoClientError::Decode(_)
            | DojoClientError::SignedOut
            | DojoClientError::ForeignRegistry { .. } => false,
        }
    }
}

impl std::fmt::Display for DojoClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DojoClientError::Network(m) => write!(f, "dojo network error: {m}"),
            DojoClientError::Status(c) => write!(f, "dojo service returned {c}"),
            DojoClientError::Decode(m) => write!(f, "dojo response decode error: {m}"),
            DojoClientError::SignedOut => {
                write!(f, "no signed-in session for this dōjō membership — sign in")
            }
            DojoClientError::ForeignRegistry { membership_registry, session_registry } => {
                write!(
                    f,
                    "membership's dōjō {membership_registry} is not the signed-in dōjō {session_registry} — token never presented"
                )
            }
        }
    }
}

impl std::error::Error for DojoClientError {}

/// Percent-encode one URL path segment (unreserved chars pass through, everything
/// else — `/` included — is encoded). [`encode_tenant_path`] applies it to each
/// segment of a tenant key.
fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Encode a `tenant_key` ("origin/org") as a MULTI-segment URL path: each
/// `/`-separated segment is percent-encoded individually, then rejoined with `/`.
/// The Worker's tenant routes are `/v1/t/[origin]/[org]/…` — TWO path segments —
/// so the `/` in the discovery path is a real separator here, NOT an encoded byte.
fn encode_tenant_path(tenant_key: &str) -> String {
    tenant_key.split('/').map(encode_path_segment).collect::<Vec<_>>().join("/")
}

/// The Worker's tenant mount, `{registry}/v1/t/{origin}/{org}` — what the rules
/// and a rules knowledge source's `url` hang off.
pub fn tenant_base_url(registry_url: &str, tenant_key: &str) -> String {
    format!("{}/v1/t/{}", registry_url.trim_end_matches('/'), encode_tenant_path(tenant_key))
}

impl DojoClient {
    /// Build a client for a membership, pointing at its registry + tenant path.
    pub fn for_membership(m: &DojoMembership) -> Self {
        Self {
            base_url: m.dojo_url.trim_end_matches('/').to_string(),
            registry_url: m.registry_url.trim_end_matches('/').to_string(),
            tenant_key: m.tenant_key.clone(),
            credential: TenantCredential::of(m),
            http: crate::http::http_client(),
        }
    }

    /// The base URL calls are made against (no trailing slash).
    #[allow(dead_code)] // consumed by C7's pull path
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The bounded HTTP client shared with federation.
    #[allow(dead_code)] // consumed by C7's pull path
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// The artifact publish/pull endpoint for this membership's tenant:
    /// `{registry_url}/v1/t/{origin}/{org}/artifacts` — the Worker's tenant route.
    fn artifacts_url(&self) -> String {
        format!("{}/artifacts", tenant_base_url(&self.registry_url, &self.tenant_key))
    }

    /// The Bearer for one call — see [`TenantCredential::bearer`].
    async fn bearer_async(&self) -> Result<String, DojoClientError> {
        self.credential.bearer().await
    }

    /// Publish (contribute) one artifact to this membership's tenant Dōjō.
    ///
    /// `POST {registry_url}/v1/t/{tenant_key}/artifacts` with the persona's bearer,
    /// JSON body = the artifact. Reuses federation's HTTP discipline (bounded
    /// connect/total timeouts via [`crate::federation::http_client`]). Errors are
    /// returned, never panicked; the caller records the outcome in the outbox.
    ///
    /// Every text field on the artifact — `title`, `body` AND `example` — MUST
    /// already be the confidentiality-checked text (see
    /// [`crate::dojo::contribute`]); this seam performs no stripping. Adding a
    /// text field to [`PublishedArtifact`] without routing it through that gate
    /// ships it raw.
    pub async fn publish_artifact(
        &self,
        art: &PublishedArtifact,
    ) -> Result<PublishArtifactResponse, DojoClientError> {
        let token = self.bearer_async().await?;
        let resp = self
            .http
            .post(self.artifacts_url())
            .bearer_auth(token)
            .json(art)
            .send()
            .await
            .map_err(|e| DojoClientError::Network(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(DojoClientError::Status(status.as_u16()));
        }
        resp.json::<PublishArtifactResponse>()
            .await
            .map_err(|e| DojoClientError::Decode(e.to_string()))
    }

    /// Pull (receive) this membership's downstream artifacts since a cursor (C7).
    ///
    /// `GET {registry_url}/v1/t/{tenant_key}/artifacts?since={since}` with the
    /// persona's bearer, parse an [`ArtifactPullResponse`] (the delta artifacts +
    /// the new cursor to persist). Mirrors [`Self::publish_artifact`]'s error
    /// discipline exactly: transport faults → [`DojoClientError::Network`],
    /// non-2xx → [`DojoClientError::Status`], an undecodable 2xx →
    /// [`DojoClientError::Decode`]. Errors are returned, never panicked — the
    /// caller (the pull loop) logs and moves on so a downstream pull can never
    /// wedge the rules-federation pull it runs beside.
    pub async fn pull_artifacts(
        &self,
        since: i64,
    ) -> Result<ArtifactPullResponse, DojoClientError> {
        let token = self.bearer_async().await?;
        let resp = self
            .http
            .get(self.artifacts_url())
            .query(&[("since", since.to_string())])
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| DojoClientError::Network(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(DojoClientError::Status(status.as_u16()));
        }
        resp.json::<ArtifactPullResponse>()
            .await
            .map_err(|e| DojoClientError::Decode(e.to_string()))
    }

    /// Fetch the rules of every pack ADOPTED at the given `(scope_key, slug)`
    /// namespaces (the P2 full-resolve leg — the daemon can't query the Dōjō DB,
    /// Fork 1). GETs `/v1/t/{tenant}/rules/resolved?ns=organization:acme,…`; the
    /// Worker unions the adopted packs with each rule's tier override applied.
    /// Best-effort at the call site — a transport/parse/status fault surfaces as
    /// an error the caller logs and skips (pack rules are additive).
    pub async fn resolved_pack_rules(
        &self,
        ns_pairs: &[(String, String)],
    ) -> Result<Vec<PackRuleWire>, DojoClientError> {
        if ns_pairs.is_empty() {
            return Ok(Vec::new());
        }
        let token = self.bearer_async().await?;
        let ns = ns_pairs
            .iter()
            .map(|(scope, slug)| format!("{scope}:{slug}"))
            .collect::<Vec<_>>()
            .join(",");
        let url =
            format!("{}/rules/resolved", tenant_base_url(&self.registry_url, &self.tenant_key));
        let resp = self
            .http
            .get(&url)
            .query(&[("ns", ns.as_str())])
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| DojoClientError::Network(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(DojoClientError::Status(resp.status().as_u16()));
        }
        Ok(resp
            .json::<ResolvedRulesResponse>()
            .await
            .map_err(|e| DojoClientError::Network(e.to_string()))?
            .rules)
    }
}

/// One resolved pack rule from `GET /v1/.../rules/resolved` — the fields the
/// daemon folds into its ruleset. Matches the Worker's `ResolvedPackRule`
/// (`dojo/src/lib/server/rules-data.ts`); extra fields there are ignored.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PackRuleWire {
    pub rule_id: String,
    pub statement: String,
    #[serde(default)]
    pub body: String,
    pub rationale: Option<String>,
    pub enforcement: String,
    #[serde(default)]
    pub source: String,
    /// The GOVERNANCE scope the pack was ADOPTED at (the adoption namespace's
    /// `scope_key`), NOT the pack's own area/category — so a federated pack rule
    /// groups on the same scope axis as a memory. Empty from a stale Worker →
    /// the daemon falls back to `general` (see `pack_rule_to_raw`). The Worker
    /// still sends `area` (the category) but the daemon no longer reads it —
    /// serde ignores the unknown field.
    #[serde(default)]
    pub scope_key: String,
}

/// The `rules/resolved` response envelope: `{ rules: [...] }`.
#[derive(Debug, serde::Deserialize)]
struct ResolvedRulesResponse {
    rules: Vec<PackRuleWire>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    fn membership(dojo_url: &str) -> DojoMembership {
        DojoMembership {
            id: uuid::Uuid::new_v4(),
            registry_url: "http://localhost:7755".into(),
            tenant_key: "github/acme".into(),
            dojo_url: dojo_url.into(),
            kind: "client".into(),
            org_slugs: vec![],
            role: "contributor".into(),
            authenticated_via: "github_oauth".into(),
            attribution_default: "anonymous".into(),
            sync_status: "authenticating".into(),
            last_seq: 0,
            last_heartbeat_at: None,
            enabled: true,
            persona: None,
        }
    }

    fn bound(slot: Option<&str>) -> DojoMembership {
        DojoMembership {
            persona: Some(sensei_store::pg_store::MembershipPersona {
                persona_id: uuid::Uuid::new_v4(),
                session_slot: slot.map(str::to_string),
            }),
            ..membership("http://127.0.0.1:9/organization/acme")
        }
    }

    // #236 step 4: the membership decides the credential — the person's session
    // when bound to a signed-in persona, nothing otherwise.
    #[test]
    #[serial(dojo_url_env)]
    fn a_bound_membership_presents_its_persona_session() {
        // Phase B: `of()` compares against the ambient dōjō — the membership
        // is at it, so the session presents. (The foreign case is pinned by
        // `a_membership_on_another_registry_presents_no_session`.)
        let mut m = bound(Some("acme-slot"));
        let registry = crate::dojo_client::settings::dojo_url();
        m.registry_url = registry.clone();
        m.dojo_url = format!("{registry}/organization/acme");
        assert_eq!(
            TenantCredential::of(&m),
            TenantCredential::Session { slot: "acme-slot".into() }
        );
    }

    #[test]
    fn an_unbound_membership_presents_nothing() {
        assert_eq!(
            TenantCredential::of(&membership("http://127.0.0.1:9/organization/acme")),
            TenantCredential::Unbound
        );
    }

    #[test]
    fn a_bound_membership_whose_persona_signed_out_presents_nothing() {
        assert!(matches!(TenantCredential::of(&bound(None)), TenantCredential::SignedOut { .. }));
    }

    // #236 step 4e: the dōjō takes the person's session only, so a membership
    // no signed-in persona has claimed asks for a sign-in — nothing is sent.
    #[tokio::test]
    async fn an_unbound_membership_asks_for_a_sign_in_before_any_call() {
        let c = DojoClient::for_membership(&membership("http://127.0.0.1:9/organization/acme"));
        let err = c.pull_artifacts(0).await.unwrap_err();
        assert!(matches!(err, DojoClientError::SignedOut), "got {err:?}");
    }

    #[tokio::test]
    async fn a_signed_out_persona_fails_the_call_before_it_is_sent() {
        // Port 9 (discard) is never answered: a Network error here would mean the
        // call went out without a credential.
        let c = DojoClient::for_membership(&bound(None));
        let err = c.pull_artifacts(0).await.unwrap_err();
        assert!(matches!(err, DojoClientError::SignedOut), "got {err:?}");
        assert!(!err.is_retryable(), "signing in again is the user's, not a retry's");
    }

    #[tokio::test]
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[serial(dojo_url_env)]
    async fn a_session_with_nothing_stored_is_signed_out_not_a_network_fault() {
        // A retryable fault here would queue the call forever behind a sign-in
        // nobody was asked for.
        // Phase B: the membership lives at the ambient dōjō, so `of()` still
        // presents the session and the Keychain miss is what reads SignedOut.
        let mut m = bound(Some(&format!("no-such-slot-{}", uuid::Uuid::new_v4())));
        let registry = crate::dojo_client::settings::dojo_url();
        m.registry_url = registry.clone();
        m.dojo_url = format!("{registry}/organization/acme");
        let c = DojoClient::for_membership(&m);
        let err = c.bearer_async().await.unwrap_err();
        assert!(matches!(err, DojoClientError::SignedOut), "got {err:?}");
    }

    fn foreign_bound() -> DojoMembership {
        let mut m = bound(Some("acme-slot"));
        // RFC 2606: never a real registry, so independent of ambient settings.
        m.registry_url = "https://foreign.invalid/".into();
        m.dojo_url = "https://foreign.invalid/organization/acme".into();
        m
    }

    // M1: a session token is presented only to the registry that minted it.
    #[test]
    fn a_membership_on_another_registry_presents_no_session() {
        assert!(
            matches!(
                TenantCredential::of(&foreign_bound()),
                TenantCredential::ForeignRegistry { .. }
            ),
            "a foreign membership must not resolve to a session"
        );
    }

    // (The matching-registry positive is the existing
    // `a_bound_membership_presents_its_persona_session`, which phase B re-points
    // at the signed-in registry when `of()` learns the check — not duplicated
    // here.)

    #[test]
    #[serial(dojo_url_env)]
    fn a_trailing_slash_does_not_make_a_registry_foreign() {
        let url = format!("{}/", crate::dojo_client::settings::dojo_url());
        let mut m = bound(Some("acme-slot"));
        m.registry_url = url.clone();
        m.dojo_url = format!("{url}organization/acme");
        assert_eq!(
            TenantCredential::of(&m),
            TenantCredential::Session { slot: "acme-slot".into() }
        );
    }

    // F3: the registry match is the EXACT origin (scheme+host+port) — a shared
    // prefix is not a match, and a registry root carrying a path is not a root.
    #[test]
    #[serial(dojo_url_env)]
    fn a_registry_that_only_shares_a_prefix_is_foreign() {
        let base = crate::dojo_client::settings::dojo_url();
        for suffix in [".evil.invalid", "/extra/path"] {
            let registry = format!("{base}{suffix}");
            let mut m = bound(Some("acme-slot"));
            m.registry_url = registry.clone();
            m.dojo_url = format!("{registry}/organization/acme");
            assert!(
                matches!(TenantCredential::of(&m), TenantCredential::ForeignRegistry { .. }),
                "{registry} shares only a prefix and must be foreign"
            );
        }
    }

    // F3: the normalization in force — scheme and host lowercase (URL
    // semantics; DNS is case-insensitive too, so no attacker mints a case
    // variant), default ports implied, one trailing slash trimmed, path must
    // be empty. Green before and after: it pins what "same registry" means.
    #[test]
    #[serial(dojo_url_env)]
    fn same_registry_normalizations_present_a_session() {
        let base = crate::dojo_client::settings::dojo_url();
        let upper = base.to_uppercase();
        let mut m = bound(Some("acme-slot"));
        m.registry_url = upper.clone();
        m.dojo_url = format!("{upper}/organization/acme");
        assert_eq!(
            TenantCredential::of(&m),
            TenantCredential::Session { slot: "acme-slot".into() }
        );
        // L3: default ports spelled out — the ambient with its implied port
        // made explicit (https → :443, http → :80) is still the ambient.
        let mut explicit = reqwest::Url::parse(&base).expect("the ambient is a URL");
        if explicit.port().is_none() {
            let default = match explicit.scheme() {
                "https" => 443,
                "http" => 80,
                other => panic!("unexpected ambient scheme: {other}"),
            };
            explicit.set_port(Some(default)).expect("a default port is a port");
        }
        let with_port = explicit.to_string().trim_end_matches('/').to_string();
        let mut m = bound(Some("acme-slot"));
        m.registry_url = with_port.clone();
        m.dojo_url = format!("{with_port}/organization/acme");
        assert_eq!(
            TenantCredential::of(&m),
            TenantCredential::Session { slot: "acme-slot".into() }
        );
    }

    // L3: `localhost` and `127.0.0.1` are different hosts — a normalizer that
    // equates them would present the session to the wrong loopback. The swap
    // is derived from the ambient, so it differs only in spelling, always.
    #[test]
    #[serial(dojo_url_env)]
    fn localhost_and_127_0_0_1_stay_foreign_to_each_other() {
        let base = crate::dojo_client::settings::dojo_url();
        let mut swapped = reqwest::Url::parse(&base).expect("the ambient is a URL");
        let other = if swapped.host_str() == Some("127.0.0.1") { "localhost" } else { "127.0.0.1" };
        swapped.set_host(Some(other)).expect("loopback is a host");
        let registry = swapped.to_string().trim_end_matches('/').to_string();
        let mut m = bound(Some("acme-slot"));
        m.registry_url = registry.clone();
        m.dojo_url = format!("{registry}/organization/acme");
        assert!(
            matches!(TenantCredential::of(&m), TenantCredential::ForeignRegistry { .. }),
            "a registry spelled on the other loopback is foreign: {registry}"
        );
    }

    // F2/M1, F-D: the minted-registry check lives in `live_session`, not
    // `of()` — `of()` stays pure (membership vs ambient), and the bearer
    // refuses a session minted for another registry: non-retryable, before
    // any refresh. Real keychain: macOS-gated, uuid persona, cleared
    // afterwards.
    #[tokio::test]
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[serial(dojo_url_env)]
    async fn a_bearer_for_a_session_minted_at_another_registry_refuses() {
        use crate::dojo_client::dojo_auth::stub::{StubDojo, TestDojoUrl};
        use crate::dojo_client::session;
        let stub = StubDojo::start(500, r#"{"error":"stub"}"#);
        let _ambient = TestDojoUrl::set(&stub.url);
        let persona = uuid::Uuid::new_v4().to_string();
        session::store_test_credentials(
            &persona,
            "rt-fake-not-a-token",
            Some("https://minted.invalid"),
        )
        .unwrap();
        // The membership is AT the current dōjō — only the session's minter
        // differs, so `of()` still presents the session and the bearer is
        // what refuses.
        let mut m = bound(Some(&persona));
        m.registry_url = stub.url.clone();
        m.dojo_url = format!("{}/organization/acme", stub.url);
        let cred = TenantCredential::of(&m);
        assert!(matches!(cred, TenantCredential::Session { .. }), "of() stays pure: {cred:?}");
        let err = cred.bearer().await.unwrap_err();
        session::clear_session(&persona).unwrap();
        assert_eq!(stub.hits(), 0, "the refusal happens before any refresh");
        assert!(
            matches!(err, DojoClientError::SignedOut),
            "a minted-elsewhere bearer asks for a sign-in, got {err:?}"
        );
        assert!(!err.is_retryable(), "no retry can mint a session for another dōjō");
    }

    // F2/M1 legacy, F-D: credentials with no minter recorded refuse the
    // bearer — non-retryable, before any refresh. The distinct error lives in
    // `live_session`; `bearer()` surfaces it as a sign-in, never a network
    // fault. Real keychain: macOS-gated, uuid persona, cleared afterwards.
    #[tokio::test]
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[serial(dojo_url_env)]
    async fn a_bearer_for_legacy_credentials_without_a_minter_refuses() {
        use crate::dojo_client::dojo_auth::stub::{StubDojo, TestDojoUrl};
        use crate::dojo_client::session;
        let stub = StubDojo::start(500, r#"{"error":"stub"}"#);
        let _ambient = TestDojoUrl::set(&stub.url);
        let persona = uuid::Uuid::new_v4().to_string();
        session::store_test_credentials(&persona, "rt-fake-not-a-token", None).unwrap();
        let mut m = bound(Some(&persona));
        m.registry_url = stub.url.clone();
        m.dojo_url = format!("{}/organization/acme", stub.url);
        let cred = TenantCredential::of(&m);
        assert!(matches!(cred, TenantCredential::Session { .. }), "of() stays pure: {cred:?}");
        let err = cred.bearer().await.unwrap_err();
        session::clear_session(&persona).unwrap();
        assert_eq!(stub.hits(), 0, "the refusal happens before any refresh");
        assert!(
            matches!(err, DojoClientError::SignedOut),
            "a legacy bearer asks for a sign-in, got {err:?}"
        );
        assert!(!err.is_retryable(), "no retry can attribute a legacy session");
    }

    #[tokio::test]
    async fn a_foreign_membership_fails_before_any_call_without_a_token() {
        // Port 9 (discard) is never answered: a Network error here would mean
        // the call went out. SignedOut would mean it tried the session first.
        // Only ForeignRegistry proves the token was never minted for this
        // registry.
        let mut m = bound(Some("acme-slot"));
        m.registry_url = "http://127.0.0.1:9/".into();
        m.dojo_url = "http://127.0.0.1:9/organization/acme".into();
        let c = DojoClient::for_membership(&m);
        let err = c.pull_artifacts(0).await.unwrap_err();
        assert!(matches!(err, DojoClientError::ForeignRegistry { .. }), "got {err:?}");
        assert!(
            err.to_string().contains("127.0.0.1:9"),
            "the refusal must name the registry, got: {err}"
        );
        assert!(!err.is_retryable(), "no retry can mint a session for another dōjō");
    }

    #[test]
    fn the_tenant_base_url_is_two_real_path_segments_under_the_registry() {
        assert_eq!(
            tenant_base_url("http://localhost:7755/", "organization/acme"),
            "http://localhost:7755/v1/t/organization/acme"
        );
        assert_eq!(tenant_base_url("http://r", "team/a b"), "http://r/v1/t/team/a%20b");
    }

    #[test]
    fn base_url_trims_trailing_slash() {
        let c = DojoClient::for_membership(&membership("http://localhost:7755/github/acme/"));
        assert_eq!(c.base_url(), "http://localhost:7755/github/acme");
    }

    #[test]
    fn artifacts_url_is_the_workers_two_segment_tenant_route() {
        // The Worker mounts /v1/t/[origin]/[org]/artifacts. The single encoded
        // segment (`github%2Facme`) was dojo-mind's mount and 404s on the Worker
        // (checked live 2026-10-12: 404 encoded, 401 two-segment).
        let c = DojoClient::for_membership(&membership("http://localhost:7755/github/acme"));
        assert_eq!(c.artifacts_url(), "http://localhost:7755/v1/t/github/acme/artifacts");
    }

    #[test]
    fn encode_path_segment_encodes_reserved_but_not_unreserved() {
        assert_eq!(encode_path_segment("github/acme/mobile"), "github%2Facme%2Fmobile");
        assert_eq!(encode_path_segment("org-1.a_b~c"), "org-1.a_b~c");
        assert_eq!(encode_path_segment("a b"), "a%20b");
    }

    #[test]
    fn client_error_retryability() {
        assert!(DojoClientError::Network("reset".into()).is_retryable());
        assert!(DojoClientError::Status(503).is_retryable());
        assert!(!DojoClientError::Status(400).is_retryable());
        assert!(!DojoClientError::Status(403).is_retryable());
        assert!(!DojoClientError::Decode("bad json".into()).is_retryable());
        assert!(!DojoClientError::SignedOut.is_retryable());
    }

    #[tokio::test]
    async fn pull_artifacts_forwards_since_and_parses_response() {
        use axum::{Json, Router, extract::Query, routing::get};
        use dojo_protocol::{
            ArtifactKind, ArtifactPayload, ArtifactPullResponse, ArtifactScope, ArtifactStatus,
            Attribution, AttributionMode, PrinciplePayload, PublishedArtifact, PulledArtifact,
            artifact_signature,
        };
        use std::collections::HashMap;

        // A fake Dōjō service: echoes `since` into the cursor and returns one
        // published principle. Echoing `since` proves the client forwarded the
        // cursor; a bad path/query would 404 and fail the parse.
        async fn artifacts(Query(q): Query<HashMap<String, String>>) -> Json<ArtifactPullResponse> {
            let since: i64 = q.get("since").and_then(|s| s.parse().ok()).unwrap_or(-1);
            let payload = ArtifactPayload::Principle(PrinciplePayload { rationale: None });
            let (title, body) =
                ("prefer small functions".to_string(), "keep units testable".to_string());
            let artifact = PublishedArtifact {
                signature: artifact_signature(
                    ArtifactKind::Principle,
                    &title,
                    &body,
                    None,
                    &payload,
                ),
                tenant_key: "github/acme".into(),
                kind: ArtifactKind::Principle,
                title,
                body,
                example: None,
                payload,
                scope: ArtifactScope { stack: Some("rust".into()), ..Default::default() },
                attribution: Attribution {
                    mode: AttributionMode::Anonymous,
                    author: None,
                    org: None,
                    anonymous_id: Some("anon-1".into()),
                },
                contributed_by: None,
                published_at: None,
            };
            Json(ArtifactPullResponse {
                artifacts: vec![PulledArtifact {
                    id: "art-1".into(),
                    seq: since + 1,
                    status: ArtifactStatus::Published,
                    artifact,
                }],
                cursor: since,
            })
        }

        let app = Router::new().route("/v1/t/{origin}/{org}/artifacts", get(artifacts));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let mut m = membership("http://localhost:7755/github/acme");
        test_bearers::set(m.id, "device-token-pull");
        m.registry_url = format!("http://{addr}");
        let c = DojoClient::for_membership(&m);

        let resp = c.pull_artifacts(7).await.expect("pull succeeds");
        assert_eq!(resp.cursor, 7, "the client forwarded since=7 (echoed as the cursor)");
        assert_eq!(resp.artifacts.len(), 1);
        assert_eq!(resp.artifacts[0].seq, 8);
        assert_eq!(resp.artifacts[0].status, ArtifactStatus::Published);
        assert_eq!(resp.artifacts[0].artifact.kind, ArtifactKind::Principle);
    }
}
