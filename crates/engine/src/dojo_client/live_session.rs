//! A persona's live dōjō session: the stored refresh token, refreshed and
//! rotated, and why there is none when there is none. The one implementation
//! of "get me a working credential for this persona" — the auth routes report
//! it, the dōjō client and the sync cycle take their bearer from it.

use crate::dojo_client::settings::dojo_url;
use crate::dojo_client::{dojo_auth, session};

/// Why a persona has no usable access token right now.
///
/// Six variants rather than one error string because they call for three
/// different responses: re-authenticate, wait, or nothing at all. An unattended
/// sync that cannot tell them apart either nags about a network blip or stays
/// quiet about a session that will never work again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// No stored session — never signed in, or signed out.
    SignedOut,
    /// The dōjō REJECTED the refresh token (401/403). Terminal, and the stored
    /// session has already been cleared.
    Rejected(String),
    /// The dōjō could not be reached, or failed — or the stored session could
    /// not be read (#283). Transient: the stored session was left alone.
    Unreachable(String),
    /// The stored session could not be read — the Keychain declined without
    /// asking (#283). The session is still there; nothing was cleared, and
    /// signing in again is not what it needs.
    CredentialUnreadable(String),
    /// The stored session was minted by ANOTHER dōjō — the token is never
    /// sent to this one. The stored session is left alone (it is valid,
    /// just elsewhere): the remedy is one fresh sign-in (sync-hardening M1).
    MintedElsewhere { minted: String, current: String },
    /// The stored session predates minter records, so it cannot be
    /// attributed to any dōjō and fails closed. The item is kept (there is
    /// no reason to clear it): the remedy is one fresh sign-in.
    Unattributed { current: String },
}

/// The detail, so callers can report the cause without destructuring.
///
/// Added because three call sites had each written the same match to pull the
/// String out — `dojo_sync`, the CLI, and the activation proxy.
impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignedOut => write!(f, "no stored session"),
            Self::Rejected(d) | Self::Unreachable(d) | Self::CredentialUnreadable(d) => {
                write!(f, "{d}")
            }
            Self::MintedElsewhere { minted, current } => write!(
                f,
                "session was minted at {minted} but the dōjō is now {current} — sign in again"
            ),
            Self::Unattributed { current } => write!(
                f,
                "stored session predates minter records and cannot be attributed to {current} — sign in again"
            ),
        }
    }
}

impl AuthError {
    /// Whether the user has to sign in again, as opposed to just waiting.
    pub fn needs_sign_in(&self) -> bool {
        matches!(
            self,
            Self::SignedOut
                | Self::Rejected(_)
                | Self::MintedElsewhere { .. }
                | Self::Unattributed { .. }
        )
    }
}

/// Classify a failed refresh: does it destroy the stored session or not?
///
/// Split out from the I/O so the decision can be tested without a dōjō. Only a
/// dead token is terminal — a 401/403, or Supabase's 400 for a refresh token it
/// has no record of ([`dojo_auth::is_dead_session`]); everything else — a 5xx,
/// any other 400, a DNS failure, a timeout — leaves the credential in place,
/// because clearing on those signs the user out for an outage they did not cause.
fn refresh_failure(e: &str) -> AuthError {
    match dojo_auth::is_dead_session(e) {
        true => AuthError::Rejected(e.to_string()),
        false => AuthError::Unreachable(e.to_string()),
    }
}

/// A persona's session, refreshed and re-stored.
#[derive(Debug, Clone)]
pub struct LiveSession {
    pub tokens: session::TokenResponse,
    pub session: session::Session,
}

/// The last session a persona refreshed to, held in memory between calls.
#[derive(Debug, Clone)]
struct Held {
    /// The refresh token that refresh rotated to — the one now in the Keychain.
    refresh: String,
    /// The dōjō that issued it.
    registry: String,
    live: LiveSession,
}

/// Every persona's held session, by Keychain slot.
///
/// One lock for all of them, held across the Keychain read and the refresh: two
/// callers racing on one refresh token would spend it twice, and the dōjō answers
/// the second spend "already used" — a rejection, which clears the session.
static HELD: std::sync::LazyLock<tokio::sync::Mutex<std::collections::HashMap<String, Held>>> =
    std::sync::LazyLock::new(Default::default);

/// The held session, when it can stand in for a refresh: it is still the one
/// the Keychain holds (a sign-out empties the slot, a new sign-in replaces it),
/// it is for this dōjō (M1), and its access token is outside its last minute
/// ([`session::Session::needs_refresh`]). Anything else refreshes.
fn reusable(
    held: Option<&Held>,
    stored_refresh: &str,
    registry: &str,
    now: i64,
) -> Option<LiveSession> {
    let h = held?;
    let current = h.refresh == stored_refresh
        && crate::dojo_client::settings::same_registry(&h.registry, registry)
        && !h.live.session.needs_refresh(now);
    current.then(|| h.live.clone())
}

/// The stored credential, or why there is none. Only a miss is `SignedOut`:
/// a Keychain that would not answer (#283) says nothing about the session, and
/// reporting "signed out" for it sends the user to sign in over a session that
/// is still there.
fn stored_session<T>(read: Result<T, crate::gateway_keys::KeychainError>) -> Result<T, AuthError> {
    read.map_err(|e| match e {
        crate::gateway_keys::KeychainError::NotFound => AuthError::SignedOut,
        other => AuthError::CredentialUnreadable(other.to_string()),
    })
}

/// One persona's usable session: the one it last refreshed to while that is still
/// current ([`reusable`]), otherwise a refresh of the stored one.
///
/// The single implementation of "get me a working credential for this persona".
/// The auth status route renders it for a human and the dōjō sync cycle uses it unattended;
/// before this existed only `status` had it, so the sync path would have grown a
/// second copy that drifted — starting with the rotation below, which is easy to
/// leave out and fails a whole session later.
///
/// Reuse is what keeps the dōjō's auth quiet: refreshing on every call cost ~49
/// refreshes an hour, each five Supabase log lines and one dead
/// `auth.refresh_tokens` row (2026-12-09), for tokens good for an hour.
///
/// Four obligations, all of which have bitten:
/// - **Rotate.** The dōjō issues a new refresh token on every use. Keeping the
///   old one invalidates the session on the NEXT call, which reads as a random
///   sign-out.
/// - **Clear only on rejection.** See [`refresh_failure`].
/// - **Never fabricate.** A persona that cannot be refreshed returns `Err`; it
///   never yields an empty or stale token that a caller would send as a bearer.
/// - **Refuse foreign.** A token minted by another dōjō — or by none on
///   record — is refused before any refresh, with the stored session left
///   alone. A refusal is not a rejection.
pub async fn live_session(persona: &str) -> Result<LiveSession, AuthError> {
    let mut held = HELD.lock().await;
    let who = persona.to_string();
    let creds = match tokio::task::spawn_blocking(move || session::load_credentials(&who)).await {
        Ok(read) => stored_session(read)?,
        Err(e) => return Err(AuthError::Unreachable(format!("session read panicked: {e}"))),
    };
    // One read serves both: the refresh token and the registry that minted
    // it. A missing refresh is a sign-out exactly as before — the minted
    // check below only ever sees a session that has a token.
    let refresh = match creds.refresh_token {
        Some(r) => r,
        None => return Err(AuthError::SignedOut),
    };
    // M1: a refresh token is never sent to a registry that did not mint it.
    // Refuse BEFORE any refresh, with the stored session left alone — a
    // refusal is not a rejection, and the session may be perfectly valid
    // at the dōjō that minted it.
    let current = dojo_url();
    match creds.minted_registry {
        None => return Err(AuthError::Unattributed { current }),
        Some(minter) => {
            if !crate::dojo_client::settings::same_registry(&minter, &current) {
                return Err(AuthError::MintedElsewhere { minted: minter, current });
            }
        }
    }

    if let Some(live) =
        reusable(held.get(persona), &refresh, &current, chrono::Utc::now().timestamp())
    {
        return Ok(live);
    }
    // Spent from here on: whatever the refresh does, the held session is not current.
    held.remove(persona);

    // The refusal above and this request agree on the dōjō by construction:
    // both use the value that was checked, not a second read.
    let tokens = match dojo_auth::refresh(&current, &refresh).await {
        Ok(t) => t,
        Err(e) => {
            let verdict = refresh_failure(&e);
            if matches!(verdict, AuthError::Rejected(_)) {
                let who = persona.to_string();
                let cleared =
                    tokio::task::spawn_blocking(move || session::clear_refresh_token(&who)).await;
                // `Rejected`'s own contract says "the stored session has already
                // been cleared". If the clear FAILED that is untrue: the dead token
                // stays in the Keychain, every cadence hits the same 401 forever, and
                // `signout`'s stated purpose is silently defeated. Report what
                // actually happened rather than asserting a cleanup that did not.
                let clear_err = match cleared {
                    Err(join) => Some(join.to_string()),
                    Ok(Err(e)) => Some(e.to_string()),
                    Ok(Ok(())) => None,
                };
                if let Some(why) = clear_err {
                    tracing::error!(persona, error = %why,
                                    "a REJECTED session could not be cleared — it will keep failing");
                    return Err(AuthError::Unreachable(format!(
                        "session was rejected but could not be cleared: {why}"
                    )));
                }
            }
            return Err(verdict);
        }
    };

    let now = chrono::Utc::now().timestamp();
    let sess = session::Session::from_response(&tokens, now);
    let rotated = tokens.refresh_token.clone();
    let who = persona.to_string();
    let stored =
        tokio::task::spawn_blocking(move || session::store_refresh_token(&who, &rotated)).await;
    // NOT discarded. The dōjō has ALREADY rotated, so the token still sitting in the
    // Keychain is dead: if this write failed, the next cadence gets a 401, clears the
    // session, and the user is signed out — with nothing anywhere explaining that a
    // healthy session was destroyed by a silent write failure. A session whose
    // rotation was not persisted must not be handed out as live.
    match stored {
        Err(e) => {
            tracing::error!(persona, error = %e, "rotated refresh token could not be stored — this session is now dead");
            return Err(AuthError::Unreachable(format!("could not store the rotated token: {e}")));
        }
        Ok(Err(e)) => {
            tracing::error!(persona, error = %e, "rotated refresh token could not be stored — this session is now dead");
            return Err(AuthError::Unreachable(format!("could not store the rotated token: {e}")));
        }
        Ok(Ok(())) => {}
    }

    let live = LiveSession { tokens, session: sess };
    let refresh = live.tokens.refresh_token.clone();
    held.insert(persona.to_string(), Held { refresh, registry: current, live: live.clone() });
    Ok(live)
}

/// A bearer token for `persona`, for callers that need only that.
///
/// Thin wrapper over [`live_session`], so the refresh, the rotation and the
/// clear-on-rejection rule cannot drift from what the auth status route reports.
pub async fn live_access_token(persona: &str) -> Result<String, AuthError> {
    live_session(persona).await.map(|s| s.tokens.access_token)
}

/// Where a handler gets a persona's bearer — a seam, so a test can sign out
/// without a Keychain. The real one is [`LiveSessions`].
#[allow(clippy::double_must_use)] // see `user_plane::UserPlane`: the attribute is async_trait's
#[async_trait::async_trait]
pub trait SessionTokens: Send + Sync {
    async fn token(&self, persona: &str) -> Result<String, AuthError>;
}

/// The Keychain's sessions, refreshed: [`live_access_token`].
pub struct LiveSessions;

#[allow(clippy::double_must_use)] // see `user_plane::UserPlane`: the attribute is async_trait's
#[async_trait::async_trait]
impl SessionTokens for LiveSessions {
    async fn token(&self, persona: &str) -> Result<String, AuthError> {
        live_access_token(persona).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #283: a Keychain refusal is not a sign-out.
    #[test]
    fn only_a_missing_session_reads_as_signed_out() {
        use crate::gateway_keys::KeychainError;
        assert!(matches!(
            stored_session::<String>(Err(KeychainError::NotFound)),
            Err(AuthError::SignedOut)
        ));
        match stored_session::<String>(Err(KeychainError::NeedsApproval)) {
            Err(e @ AuthError::CredentialUnreadable(_)) => {
                assert!(e.to_string().contains("needs approval"), "{e}");
                assert!(!e.needs_sign_in());
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(stored_session::<String>(Ok("rt".into())).ok().as_deref(), Some("rt"));
    }

    #[test]
    fn the_two_signed_out_reasons_carry_different_remedies() {
        // `AuthError` has always known the difference; `status` did not report
        // it, so every caller saw one undifferentiated `signedIn: false`.
        // Rejected means the credential is GONE (already cleared) and a sign-in
        // fixes it. Unreachable means it was deliberately left alone and a
        // sign-in fixes nothing — it just destroys a working session.
        assert!(AuthError::SignedOut.needs_sign_in());
        assert!(AuthError::Rejected("401".into()).needs_sign_in());
        assert!(!AuthError::Unreachable("504 request_timeout".into()).needs_sign_in());
    }

    #[test]
    fn only_a_401_or_403_is_terminal_enough_to_destroy_the_stored_session() {
        // This classification decides whether a refresh token is DELETED. Get it
        // backwards and a dōjō that is briefly unreachable signs the user out of
        // every persona — recoverable only by a fresh browser sign-in.
        //
        // A 5xx is the case that matters: it comes back from the same code path
        // as a 401, looks equally like "the server said no", and is precisely the
        // failure a retry fixes.
        // A refresh token the dōjō has no record of is as dead as a 401 — the
        // session belongs to another dōjō, or was revoked. Supabase says so with
        // a 400 and an error_code (2026-11-03: a session from the local dev dōjō,
        // offered to production, was kept as "unreachable" every minute and the
        // app never offered Sign in).
        for terminal in [
            "dōjō returned 401: bad refresh",
            "dōjō returned 403",
            r#"dōjō returned 400: {"code":400,"error_code":"refresh_token_not_found","msg":"Invalid Refresh Token: Refresh Token Not Found"}"#,
            r#"dōjō returned 400: {"code":400,"error_code":"refresh_token_already_used","msg":"Invalid Refresh Token: Already Used"}"#,
        ] {
            assert!(
                matches!(refresh_failure(terminal), AuthError::Rejected(_)),
                "{terminal} must clear the session"
            );
        }
        for transient in [
            "dōjō returned 500: boom",
            "dōjō returned 502",
            // Any other 400 is a request the dōjō did not like, not a dead token.
            r#"dōjō returned 400: {"code":400,"error_code":"validation_failed"}"#,
            "dōjō returned 400: bad request",
            "error sending request: connection refused",
            "operation timed out",
        ] {
            assert!(
                matches!(refresh_failure(transient), AuthError::Unreachable(_)),
                "{transient} must LEAVE the session alone"
            );
        }
    }

    fn held(refresh: &str, registry: &str, expires_at: i64) -> Held {
        let tokens = session::TokenResponse {
            access_token: format!("at-{refresh}"),
            refresh_token: refresh.to_string(),
            expires_in: 3600,
            provider_token: None,
            user: None,
        };
        Held {
            refresh: refresh.to_string(),
            registry: registry.to_string(),
            live: LiveSession { tokens, session: session::Session { expires_at } },
        }
    }

    /// 2026-12-09: every dōjō call refreshed the session first — ~49 refreshes an
    /// hour, five Supabase log lines and one dead `auth.refresh_tokens` row each.
    /// An access token is good for an hour; a held one is used until near expiry.
    #[test]
    fn a_held_session_is_reused_while_its_token_is_the_stored_one_and_fresh() {
        let h = held("rt-2", "https://dojo.example", 10_000);
        let got = reusable(Some(&h), "rt-2", "https://dojo.example", 5_000);
        assert_eq!(got.map(|s| s.tokens.access_token).as_deref(), Some("at-rt-2"));
    }

    #[test]
    fn nothing_held_means_a_refresh() {
        assert!(reusable(None, "rt-2", "https://dojo.example", 5_000).is_none());
    }

    /// Sign-out empties the Keychain and a new sign-in stores a different token:
    /// either way the held session is no longer the stored one and must not be used.
    #[test]
    fn a_held_session_is_dropped_once_the_stored_refresh_token_changes() {
        let h = held("rt-2", "https://dojo.example", 10_000);
        assert!(reusable(Some(&h), "rt-new-sign-in", "https://dojo.example", 5_000).is_none());
    }

    /// The same early margin `Session::needs_refresh` reports: a token handed out
    /// in its last minute could expire mid-request.
    #[test]
    fn a_held_session_is_not_reused_in_its_last_minute() {
        let h = held("rt-2", "https://dojo.example", 10_000);
        assert!(reusable(Some(&h), "rt-2", "https://dojo.example", 9_941).is_none());
        assert!(reusable(Some(&h), "rt-2", "https://dojo.example", 9_939).is_some());
    }

    /// M1 holds for a held token as for a stored one: never presented to another dōjō.
    #[test]
    fn a_held_session_is_never_reused_for_another_dojo() {
        let h = held("rt-2", "https://dojo.example", 10_000);
        assert!(reusable(Some(&h), "rt-2", "http://127.0.0.1:5173", 5_000).is_none());
    }

    #[test]
    fn every_auth_error_says_whether_signing_in_again_is_required() {
        // The cycle skips a persona on any of these; only one of them is worth
        // telling the user about, so the variants must stay distinguishable
        // rather than collapsing into one "auth failed".
        assert!(AuthError::SignedOut.needs_sign_in());
        assert!(AuthError::Rejected("401".into()).needs_sign_in());
        assert!(
            !AuthError::Unreachable("timeout".into()).needs_sign_in(),
            "a network blip is not a sign-out"
        );
    }
}
