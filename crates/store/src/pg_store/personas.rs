//! Persona resolution — turning a raw git author email into a working identity.
//!
//! `repository_metrics.identity` is whatever a commit's author trailer said. One
//! human routinely configures several addresses across machines and repos, and
//! deliberately keeps some apart (business vs personal vs employer). Reading
//! metrics per email therefore fragments one identity across many rows while also
//! risking merging identities the user wants separate.
//!
//! Resolution is a DERIVATION, never a rewrite: `identity` keeps the raw email and
//! `persona_id` is filled alongside it. That is what makes re-attribution
//! re-runnable — reassign an email to a different persona and re-resolve, with the
//! original assertion still there to resolve from.

use super::{PersonaIdentityRow, PgStore};

/// The `personas.session_slot` value for a persona name.
///
/// The persona reaches the daemon from a QUERY STRING, so its case is the
/// caller's choice, not a fact. The Keychain side settled this long ago —
/// `dojo_client::session::account_for` lowercases, with a test spelling out that
/// "Sensei-HQ" and "sensei-hq" must not become two half-signed-in states — and
/// the registry has to agree or the two halves of a sign-out disagree about
/// which row they are talking about.
///
/// One function for the write and the clear so they cannot drift: they did, and
/// `?persona=Sensei-HQ` deleted the credentials while matching no row, leaving
/// `session_slot` set for [`PgStore::signed_in_personas`] to keep enumerating.
fn slot_of(persona: &str) -> String {
    persona.to_lowercase()
}

/// One persona as the sign-in list needs it.
///
/// Includes personas that have NEVER been connected — sensei infers them from
/// commit authorship, so a fresh install has several, and they are precisely the
/// ones a "connect an identity" list exists to offer. `forge_token_rows` cannot
/// serve this: it filters to signed-in personas on purpose.
#[derive(Debug, Clone)]
pub struct PersonaRow {
    pub label: String,
    pub github_login: Option<String>,
    /// `None` = never signed in from this machine.
    pub session_slot: Option<String>,
    pub verified: bool,
    pub state: String,
    pub expires_at: Option<i64>,
}

impl PgStore {
    /// The KEYCHAIN SLOTS of personas that have completed a dōjō sign-in.
    ///
    /// The persona registry. `docs/spec/dojo/daemon-sync.md` §3 originally proposed
    /// a `sensei.dojo_personas` table for it; the registry already existed in
    /// `sensei.personas`, so the table was never created.
    ///
    /// **Returns `session_slot`, NOT `label`, and that is the whole subtlety.**
    /// The spec's first version claimed they were the same string. They are not:
    /// `link_persona_identity` REWRITES `label` to the verified GitHub login, so a
    /// user who signs in as `default` ends up with a row labelled `sensei-hq-org`
    /// whose session is still at `refresh_token.default`. Returning the label sent
    /// `live_access_token` looking for a slot that does not exist, which reported
    /// `SignedOut`, skipped the persona, and left the cycle claiming success while
    /// pushing nothing. Observed live before this column existed, not theorised.
    ///
    /// Both conditions are needed. `session_slot IS NOT NULL` is the one that
    /// matters — it is written at sign-in, cleared by
    /// [`Self::clear_persona_session`] at sign-out, and is the only field that
    /// names a real Keychain entry. `verified_at IS NOT NULL` is kept beside it
    /// so a row that was given a slot but never completed the OAuth callback is
    /// not enumerated.
    ///
    /// This comment used to claim `verified_at` was what kept a signed-out row
    /// from being re-enumerated. It was false in both halves: sign-out cleared
    /// neither column, and `verified_at` is never cleared at all, so the cycle
    /// went on listing signed-out personas every cadence forever.
    ///
    /// A row proves a sign-in HAPPENED, not that its token is still valid — the
    /// caller resolves a live access token per slot and skips the expired ones.
    pub async fn signed_in_personas(&self) -> Result<Vec<String>, String> {
        let rows: Vec<(String,)> = sqlx_core::query_as::query_as(
            "SELECT session_slot FROM sensei.personas \
              WHERE session_slot IS NOT NULL AND verified_at IS NOT NULL \
              ORDER BY session_slot",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("signed_in_personas: {e}"))?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Release a persona's Keychain slot — the DATABASE half of signing out.
    ///
    /// Returns whether a row actually held the slot, so the caller can tell "I
    /// forgot your session" from "there was nothing to forget". Reporting success
    /// either way would hide a persona/slot mismatch, which is the class of bug
    /// `session_slot` exists to make visible.
    ///
    /// Clears ONLY the slot. `verified_at`, `github_login` and `github_user_id`
    /// stay: which GitHub account this persona is remains true after a sign-out,
    /// and discarding it would force a second OAuth round trip to re-learn
    /// something already proved. [`Self::signed_in_personas`] requires the slot,
    /// so nulling it is sufficient to stop the sync cycle picking the row up.
    ///
    /// Takes the PERSONA as the caller has it — a query-string parameter whose
    /// case is not a fact — and normalises through [`slot_of`], the same function
    /// the sign-in writes with. Comparing the raw parameter meant
    /// `?persona=Sensei-HQ` cleared the Keychain (which lowercases) and matched
    /// no row, which is the original defect restored by a capital letter.
    pub async fn clear_persona_session(&self, persona: &str) -> Result<bool, String> {
        let res = sqlx_core::query::query(
            "UPDATE sensei.personas SET session_slot = NULL, modified_at = now() \
              WHERE session_slot = $1",
        )
        .bind(slot_of(persona))
        .execute(&self.pool)
        .await
        .map_err(|e| format!("clear_persona_session: {e}"))?;
        Ok(res.rows_affected() > 0)
    }

    /// The persona holding a Keychain session slot, if any.
    pub async fn persona_id_for_slot(&self, slot: &str) -> Result<Option<uuid::Uuid>, String> {
        let row: Option<(uuid::Uuid,)> =
            sqlx_core::query_as::query_as("SELECT id FROM sensei.personas WHERE session_slot = $1")
                .bind(slot)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| format!("persona_id_for_slot: {e}"))?;
        Ok(row.map(|r| r.0))
    }

    /// Create a persona, or return the existing one with that label.
    ///
    /// Idempotent on `lower(label)` so a re-run of a seed/backfill converges
    /// instead of erroring or duplicating.
    pub async fn upsert_persona(&self, label: &str, is_self: bool) -> Result<uuid::Uuid, String> {
        let row: (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.personas(label, is_self) VALUES($1, $2) \
             ON CONFLICT (lower(label)) DO UPDATE SET is_self = EXCLUDED.is_self, \
                                                      modified_at = now() \
             RETURNING id",
        )
        .bind(label)
        .bind(is_self)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("upsert_persona: {e}"))?;
        Ok(row.0)
    }

    /// Attach a git author email to a persona.
    ///
    /// Moving an email between personas is a legitimate correction (the user
    /// realises an address belongs to the other identity), so a conflict on the
    /// live-email index REASSIGNS rather than failing. Re-running
    /// [`Self::resolve_persona_ids`] afterwards moves the metric rows with it.
    pub async fn link_persona_email(
        &self,
        persona_id: &uuid::Uuid,
        email: &str,
        source: &str,
    ) -> Result<(), String> {
        // Clear any live claim by another persona first: the partial unique index
        // is on lower(email) across ALL personas, so a plain upsert on the
        // (persona_id, email) PK would hit the index instead of reassigning.
        sqlx_core::query::query(
            "UPDATE sensei.persona_emails SET removed_at = now() \
              WHERE lower(email) = lower($1) AND removed_at IS NULL AND persona_id <> $2",
        )
        .bind(email)
        .bind(persona_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("link_persona_email (clear): {e}"))?;

        sqlx_core::query::query(
            "INSERT INTO sensei.persona_emails(persona_id, email, source) VALUES($1, $2, $3) \
             ON CONFLICT (persona_id, email) DO UPDATE SET removed_at = NULL, \
                                                           source = EXCLUDED.source",
        )
        .bind(persona_id)
        .bind(email)
        .bind(source)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("link_persona_email: {e}"))?;
        Ok(())
    }

    /// Fill `repository_metrics.persona_id` from `identity` via the email map.
    ///
    /// Idempotent and re-runnable — that is the point. It rewrites the resolved
    /// column only, leaving `identity` untouched, so a persona reassignment is
    /// corrected by simply running this again.
    ///
    /// Rows whose email maps to no persona are set to NULL rather than guessed:
    /// an unrecognised author is genuinely unknown, and inventing an attribution
    /// would put someone else's commits in the user's own numbers.
    ///
    /// Returns rows updated.
    pub async fn resolve_persona_ids(&self) -> Result<u64, String> {
        let n = sqlx_core::query::query(
            "UPDATE sensei.repository_metrics rm \
                SET persona_id = pe.persona_id \
               FROM sensei.persona_emails pe \
              WHERE pe.removed_at IS NULL \
                AND lower(pe.email) = lower(rm.identity) \
                AND rm.identity IS NOT NULL \
                AND rm.persona_id IS DISTINCT FROM pe.persona_id",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| format!("resolve_persona_ids: {e}"))?
        .rows_affected();
        Ok(n)
    }

    /// Every distinct `identity` in the metric store that no live persona email
    /// claims — the addresses awaiting assignment.
    ///
    /// This is what makes an unrecognised author VISIBLE instead of silently
    /// unattributed. Without it a new machine's gitconfig quietly produces
    /// personaless rows that no per-identity read ever surfaces.
    pub async fn unassigned_identities(&self) -> Result<Vec<(String, i64)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT rm.identity, count(*)::int8 \
               FROM sensei.repository_metrics rm \
              WHERE rm.identity IS NOT NULL \
                AND NOT EXISTS ( \
                      SELECT 1 FROM sensei.persona_emails pe \
                       WHERE pe.removed_at IS NULL \
                         AND lower(pe.email) = lower(rm.identity)) \
              GROUP BY rm.identity ORDER BY count(*) DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("unassigned_identities: {e}"))
    }

    /// Record a persona's VERIFIED GitHub identity, and adopt the account's
    /// emails as claimed aliases.
    ///
    /// `persona_hint` is only a FALLBACK. The hint is the Keychain slot the
    /// session was loaded from, which is not evidence of who signed in — a slot
    /// named `sensei-hq` can perfectly well hold the devuser account, as it
    /// does on this machine after an early double sign-in. Trusting it would
    /// stamp one human's verified login onto another's persona.
    ///
    /// Resolution runs strongest-evidence-first:
    ///
    /// 1. `github_user_id` — the same account, definitively. Not the login: a
    ///    login can be RENAMED and the numeric id cannot, so matching on the
    ///    login forks one human into two personas the day they rename.
    /// 2. `primary_email` against a live persona email — the same human under a
    ///    name we inferred earlier. Passed explicitly rather than taken from
    ///    `verified_emails`, which is unordered: the account's identifying
    ///    address is a specific one, not whichever happens to sort first.
    /// 3. The hint.
    /// 4. A new persona labelled with the verified login.
    ///
    /// Steps 2 and 3 refuse to land on a persona ALREADY verified as a different
    /// GitHub account. Two accounts sharing an address (a work address on both a
    /// personal and an org account) would otherwise let the second sign-in
    /// silently take over the first's persona and re-attribute its history.
    pub async fn link_persona_identity(
        &self,
        persona_identity: &PersonaIdentityRow<'_>,
    ) -> Result<uuid::Uuid, String> {
        let &PersonaIdentityRow {
            persona_hint,
            github_login,
            github_user_id,
            primary_email,
            verified_emails,
        } = persona_identity;
        let id = match self
            .resolve_persona_for_identity(persona_hint, github_user_id, primary_email)
            .await?
        {
            Some(id) => id,
            None => self.upsert_persona(github_login, true).await?,
        };

        // The label is REPLACED by the verified login only while the persona is
        // still unverified, and only when no other persona already holds that
        // label. Once a user has chosen a display name, re-verification must not
        // silently overwrite it — preferring `sensei-hq` to `sensei-hq-org` is a
        // legitimate choice, not drift to correct.
        sqlx_core::query::query(
            "UPDATE sensei.personas p \
                SET github_login = $2, github_user_id = $3, verified_at = now(), \
                    label = CASE WHEN p.verified_at IS NULL AND NOT EXISTS ( \
                                      SELECT 1 FROM sensei.personas o \
                                       WHERE lower(o.label) = lower($2) AND o.id <> p.id) \
                                 THEN $2 ELSE p.label END, \
                    session_slot = $4, \
                    modified_at = now() \
              WHERE p.id = $1",
        )
        .bind(id)
        .bind(github_login)
        .bind(github_user_id)
        // The slot the session was actually stored under — the hint string, NOT
        // the label the line above may have just rewritten. Recording it here is
        // what keeps the registry's lookup key and the Keychain key the same
        // string; deriving one from the other is what silently skipped the
        // persona. Through [`slot_of`], so the sign-out that has to find this row
        // again normalises with the same function rather than a second copy of
        // the rule.
        .bind(slot_of(persona_hint))
        .execute(&self.pool)
        .await
        .map_err(|e| format!("link_persona_identity (verify): {e}"))?;

        for email in verified_emails {
            self.link_persona_email(&id, email, "claimed").await?;
        }
        Ok(id)
    }

    /// Which existing persona this GitHub account belongs to, if any.
    ///
    /// See [`Self::link_persona_identity`] for why the order is what it is.
    async fn resolve_persona_for_identity(
        &self,
        persona_hint: &str,
        github_user_id: i64,
        primary_email: Option<&str>,
    ) -> Result<Option<uuid::Uuid>, String> {
        let found: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.personas WHERE github_user_id = $1",
        )
        .bind(github_user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("resolve_persona_for_identity (by id): {e}"))?;
        if let Some((id,)) = found {
            return Ok(Some(id));
        }

        // `github_user_id IS NULL OR = $2` is the claim guard: an unverified
        // persona is free to claim, a persona verified as THIS account is
        // already ours, and one verified as another account is off limits.
        if let Some(email) = primary_email {
            let by_email: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
                "SELECT p.id FROM sensei.personas p \
                   JOIN sensei.persona_emails pe ON pe.persona_id = p.id \
                  WHERE pe.removed_at IS NULL AND lower(pe.email) = lower($1) \
                    AND (p.github_user_id IS NULL OR p.github_user_id = $2) \
                  LIMIT 1",
            )
            .bind(email)
            .bind(github_user_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| format!("resolve_persona_for_identity (by email): {e}"))?;
            if let Some((id,)) = by_email {
                return Ok(Some(id));
            }
        }

        let by_hint: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.personas \
              WHERE lower(label) = lower($1) \
                AND (github_user_id IS NULL OR github_user_id = $2)",
        )
        .bind(persona_hint)
        .bind(github_user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("resolve_persona_for_identity (by hint): {e}"))?;
        Ok(by_hint.map(|(id,)| id))
    }
}

/// A persona's forge-token standing, as the scheduled check needs it.
///
/// Keyed on `session_slot` rather than the persona LABEL: the Keychain account
/// is `credentials.<session_slot>`, and `link_persona_identity` rewrites
/// `label` to the verified GitHub login — so a user who signed in as `default`
/// ends up labelled `sensei-hq-org` while the credential still lives at
/// `.default`. Reading the label here would look for a slot that does not exist,
/// report SignedOut, and skip the persona silently. That exact bug shipped once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeTokenRow {
    pub session_slot: String,
    pub state: String,
    /// Unix seconds. `None` when no expiry has ever been learned — see the
    /// column comment: GoTrue does not report the provider's expiry.
    pub expires_at: Option<i64>,
}

impl PgStore {
    /// Every persona, connected or not, for the sign-in list.
    ///
    /// Ordered so the connected ones come first: they are the rows a user is
    /// most likely to be looking for, and an inferred persona they have never
    /// heard of should not head the list.
    /// The identity chosen as the default in sensei, if one is:
    /// `(label, session_slot)`.
    pub async fn chosen_default_persona(&self) -> Result<Option<(String, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT label, session_slot FROM sensei.personas WHERE is_chosen_default",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("chosen_default_persona: {e}"))
    }

    /// Choose `label` as the default identity, moving the choice from any
    /// other. `false` when no identity has that label — nothing moves.
    pub async fn choose_default_persona(&self, label: &str) -> Result<bool, String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        let exists: Option<(uuid::Uuid,)> = sqlx_core::query_as::query_as(
            "SELECT id FROM sensei.personas WHERE lower(label) = lower($1)",
        )
        .bind(label)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| format!("choose_default_persona: {e}"))?;
        let Some((id,)) = exists else { return Ok(false) };
        sqlx_core::query::query(
            "UPDATE sensei.personas SET is_chosen_default = false, modified_at = now() WHERE is_chosen_default AND id <> $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("choose_default_persona: clear: {e}"))?;
        sqlx_core::query::query(
            "UPDATE sensei.personas SET is_chosen_default = true, modified_at = now() WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("choose_default_persona: set: {e}"))?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// The identities that own `email` (#296): `(label, session_slot)`.
    /// Case-insensitive, current aliases only.
    pub async fn personas_owning_email(
        &self,
        email: &str,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        sqlx_core::query_as::query_as(
            "SELECT DISTINCT p.label, p.session_slot \
               FROM sensei.personas p \
               JOIN sensei.persona_emails pe ON pe.persona_id = p.id \
              WHERE pe.removed_at IS NULL AND lower(pe.email) = lower($1) \
              ORDER BY p.label",
        )
        .bind(email)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("personas_owning_email: {e}"))
    }

    /// The keychain slot of the identity verified as this GitHub account, if one
    /// on this machine is (#300). `None` when no identity holds the account, or
    /// one does but has never signed in here.
    pub async fn session_slot_of_github_account(
        &self,
        github_user_id: i64,
    ) -> Result<Option<String>, String> {
        let row: Option<(Option<String>,)> = sqlx_core::query_as::query_as(
            "SELECT session_slot FROM sensei.personas WHERE github_user_id = $1",
        )
        .bind(github_user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("session_slot_of_github_account: {e}"))?;
        Ok(row.and_then(|(slot,)| slot))
    }

    pub async fn persona_rows(&self) -> Result<Vec<PersonaRow>, String> {
        type Row = (
            String,
            Option<String>,
            Option<String>,
            bool,
            String,
            Option<chrono::DateTime<chrono::Utc>>,
        );
        let rows: Vec<Row> = sqlx_core::query_as::query_as(
            "SELECT label \
                  , github_login \
                  , session_slot \
                  , (verified_at IS NOT NULL) AS verified \
                  , forge_token_state::text \
                  , forge_token_expires_at \
               FROM sensei.personas \
              ORDER BY (session_slot IS NULL), label",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("persona_rows: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(label, github_login, session_slot, verified, state, exp)| PersonaRow {
                label,
                github_login,
                session_slot,
                verified,
                state,
                expires_at: exp.map(|t| t.timestamp()),
            })
            .collect())
    }

    /// Every persona whose forge token the scheduled check should consider.
    ///
    /// Filters on `session_slot IS NOT NULL` for the reason above, and on
    /// `verified_at IS NOT NULL` so a row whose slot survives a sign-out is not
    /// re-enumerated — the same pair `signed_in_personas` uses.
    pub async fn forge_token_rows(&self) -> Result<Vec<ForgeTokenRow>, String> {
        let rows: Vec<(String, String, Option<chrono::DateTime<chrono::Utc>>)> =
            sqlx_core::query_as::query_as(
                "SELECT session_slot, forge_token_state::text, forge_token_expires_at \
                   FROM sensei.personas \
                  WHERE session_slot IS NOT NULL AND verified_at IS NOT NULL \
                  ORDER BY session_slot",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| format!("forge_token_rows: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(session_slot, state, exp)| ForgeTokenRow {
                session_slot,
                state,
                expires_at: exp.map(|t| t.timestamp()),
            })
            .collect())
    }

    /// Record what the check learned.
    ///
    /// `expires_at` is `Option` and is written ONLY when `Some`: a probe that
    /// confirms the token is alive but carries no expiry header must not erase
    /// an expiry learned earlier. Overwriting it with NULL would silently
    /// downgrade a known deadline to `unknown` and turn a `Refresh` into a
    /// `Verify` on every subsequent run.
    ///
    /// `checked_at` is always stamped, so "we asked and learned nothing" is
    /// distinguishable from "we never asked".
    ///
    /// A probe with no expiry keeps the known deadline — unless the token is live
    /// and that deadline has passed: then it was another token's, and is cleared
    /// (a dead token keeps it, as the reason it died).
    pub async fn set_forge_token_state(
        &self,
        session_slot: &str,
        state: &str,
        expires_at: Option<i64>,
    ) -> Result<(), String> {
        let exp = expires_at.and_then(chrono::DateTime::from_timestamp_secs);
        sqlx_core::query::query(
            "UPDATE sensei.personas \
                SET forge_token_state      = $2::sensei.forge_token_state \
                  , forge_token_expires_at = CASE \
                        WHEN $3 IS NOT NULL THEN $3 \
                        WHEN $2 = 'active' AND forge_token_expires_at <= now() THEN NULL \
                        ELSE forge_token_expires_at END \
                  , forge_token_checked_at = now() \
                  , modified_at            = now() \
              WHERE session_slot = $1",
        )
        .bind(session_slot)
        .bind(state)
        .bind(exp)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("set_forge_token_state: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod forge_token_state_tests {
    use super::*;

    /// Remove what a test created. These run against a SHARED `sensei_test`, and
    /// a persona with a `session_slot` + `verified_at` is by definition
    /// "signed in" — so leaving one behind makes
    /// `dojo_sync::a_pass_with_no_signed_in_personas_is_a_no_op` fail for a
    /// reason that has nothing to do with dojo_sync. It did: 21 rows accumulated
    /// before this existed.
    async fn cleanup(pg: &PgStore, slot: &str) {
        sqlx_core::query::query("DELETE FROM sensei.personas WHERE session_slot = $1")
            .bind(slot)
            .execute(pg.pool())
            .await
            .ok();
    }

    async fn seed(pg: &PgStore, slot: &str) -> uuid::Uuid {
        let id = uuid::Uuid::new_v4();
        sqlx_core::query::query(
            "INSERT INTO sensei.personas (id, label, session_slot, verified_at) \
             VALUES ($1, $2, $2, now())",
        )
        .bind(id)
        .bind(slot)
        .execute(pg.pool())
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn a_new_persona_starts_unknown_not_active() {
        // The default must not flatter. A stored token nobody has verified is
        // `unknown`; calling it `active` would make the very first check decide
        // `Refresh` on a credential whose standing has never been established.
        let pg = PgStore::test_store().await;
        let slot = format!("ztest-fts-{}", uuid::Uuid::new_v4());
        seed(&pg, &slot).await;
        let row = pg.forge_token_rows().await.unwrap().into_iter().find(|r| r.session_slot == slot);
        let row = row.expect("the seeded persona is enumerated");
        assert_eq!(row.state, "unknown");
        assert_eq!(row.expires_at, None);
        cleanup(&pg, &slot).await;
    }

    #[tokio::test]
    async fn a_probe_with_no_expiry_does_not_erase_one_already_known() {
        // The load-bearing case. GitHub returns the expiry header on some calls
        // and not others, so a successful probe that carries none must leave the
        // deadline standing. Overwriting with NULL would downgrade a known
        // expiry to `unknown` and turn every later run into a Verify — the token
        // would then be re-probed forever instead of refreshed on time.
        let pg = PgStore::test_store().await;
        let slot = format!("ztest-fts-{}", uuid::Uuid::new_v4());
        seed(&pg, &slot).await;

        pg.set_forge_token_state(&slot, "active", Some(1_800_000_000)).await.unwrap();
        pg.set_forge_token_state(&slot, "active", None).await.unwrap();

        let row = pg
            .forge_token_rows()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.session_slot == slot)
            .expect("row");
        assert_eq!(
            row.expires_at,
            Some(1_800_000_000),
            "a probe carrying no expiry must not erase the one we already had"
        );
        assert_eq!(row.state, "active");
        cleanup(&pg, &slot).await;
    }

    #[tokio::test]
    async fn a_live_token_is_not_left_reading_a_deadline_that_has_passed() {
        // 2026-11-03: a fresh sign-in gave a token whose responses carry no expiry
        // header, and the stored deadline was the old token's — hours in the past.
        // The token answered 200 and the app said "credential expired". A deadline
        // a live token has outlived is not the token's; it is cleared.
        let pg = PgStore::test_store().await;
        let slot = format!("ztest-fts-{}", uuid::Uuid::new_v4());
        seed(&pg, &slot).await;
        pg.set_forge_token_state(&slot, "active", Some(1_700_000_000)).await.unwrap();
        pg.set_forge_token_state(&slot, "active", None).await.unwrap();
        let row = pg
            .forge_token_rows()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.session_slot == slot)
            .expect("row");
        assert_eq!((row.state.as_str(), row.expires_at), ("active", None));
        cleanup(&pg, &slot).await;
    }

    #[tokio::test]
    async fn marking_dead_is_recorded_and_the_expiry_is_kept_as_evidence() {
        // The expiry is WHY it is dead. Clearing it on death would discard the
        // reason and leave the UI unable to say more than "not working".
        let pg = PgStore::test_store().await;
        let slot = format!("ztest-fts-{}", uuid::Uuid::new_v4());
        seed(&pg, &slot).await;
        pg.set_forge_token_state(&slot, "active", Some(1_700_000_000)).await.unwrap();
        pg.set_forge_token_state(&slot, "dead", None).await.unwrap();
        let row = pg
            .forge_token_rows()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.session_slot == slot)
            .expect("row");
        assert_eq!(row.state, "dead");
        assert_eq!(row.expires_at, Some(1_700_000_000));
        cleanup(&pg, &slot).await;
    }
}

#[cfg(test)]
mod session_slot_of_github_account_tests {
    use super::*;

    // #300's account guard asks: which identity on this machine holds this
    // GitHub account? A wrong answer either refuses a renewal or lets a sign-in
    // re-point another identity's slot.
    async fn seed(pg: &PgStore, label: &str, slot: Option<&str>, gh_id: i64) {
        sqlx_core::query::query(
            "INSERT INTO sensei.personas (id, label, session_slot, github_user_id, verified_at) \
             VALUES (gen_random_uuid(), $1, $2, $3, now())",
        )
        .bind(label)
        .bind(slot)
        .bind(gh_id)
        .execute(pg.pool())
        .await
        .unwrap();
    }
    async fn cleanup(pg: &PgStore, label: &str) {
        sqlx_core::query::query("DELETE FROM sensei.personas WHERE label = $1")
            .bind(label)
            .execute(pg.pool())
            .await
            .ok();
    }
    fn fresh_id() -> i64 {
        // Far above any real GitHub id, and unique per run.
        9_000_000_000 + (uuid::Uuid::new_v4().as_u128() % 1_000_000_000) as i64
    }

    #[tokio::test]
    async fn names_the_slot_of_the_identity_that_holds_the_account() {
        let pg = PgStore::test_store().await;
        let (label, id) = (format!("ztest-ssga-{}", uuid::Uuid::new_v4()), fresh_id());
        seed(&pg, &label, Some(&label), id).await;
        assert_eq!(pg.session_slot_of_github_account(id).await.unwrap(), Some(label.clone()));
        cleanup(&pg, &label).await;
    }

    #[tokio::test]
    async fn an_account_no_identity_holds_has_no_slot() {
        let pg = PgStore::test_store().await;
        assert_eq!(pg.session_slot_of_github_account(fresh_id()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_holder_that_never_signed_in_here_has_no_slot() {
        let pg = PgStore::test_store().await;
        let (label, id) = (format!("ztest-ssga-{}", uuid::Uuid::new_v4()), fresh_id());
        seed(&pg, &label, None, id).await;
        assert_eq!(pg.session_slot_of_github_account(id).await.unwrap(), None);
        cleanup(&pg, &label).await;
    }
}

#[cfg(test)]
mod personas_owning_email_tests {
    use super::*;

    // #296: the default identity is the one owning the global git email.
    async fn seed(pg: &PgStore, label: &str, email: &str, removed: bool) {
        let (id,): (uuid::Uuid,) = sqlx_core::query_as::query_as(
            "INSERT INTO sensei.personas (id, label) VALUES (gen_random_uuid(), $1) RETURNING id",
        )
        .bind(label)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        sqlx_core::query::query(
            "INSERT INTO sensei.persona_emails (persona_id, email, source, removed_at) \
             VALUES ($1, $2, 'git', CASE WHEN $3 THEN now() END)",
        )
        .bind(id)
        .bind(email)
        .bind(removed)
        .execute(pg.pool())
        .await
        .unwrap();
    }
    async fn cleanup(pg: &PgStore, label: &str) {
        sqlx_core::query::query("DELETE FROM sensei.personas WHERE label = $1")
            .bind(label)
            .execute(pg.pool())
            .await
            .ok();
    }

    #[tokio::test]
    async fn finds_the_owner_case_insensitively_and_ignores_removed_aliases() {
        let pg = PgStore::test_store().await;
        let tag = uuid::Uuid::new_v4();
        let (owner, former) = (format!("ztest-poe-a-{tag}"), format!("ztest-poe-b-{tag}"));
        let email = format!("ztest-{tag}@example.com");
        seed(&pg, &owner, &email, false).await;
        seed(&pg, &former, &email, true).await;
        let got = pg.personas_owning_email(&email.to_uppercase()).await.unwrap();
        assert_eq!(got, vec![(owner.clone(), None)]);
        cleanup(&pg, &owner).await;
        cleanup(&pg, &former).await;
    }
}
