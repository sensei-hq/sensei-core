//! The federation pull loop: every interval, pull each pull-capable knowledge
//! source and each Dōjō membership's downstream artifacts. Its upstream twin is
//! [`crate::tasks::contribute_scheduler`]; what a pull does lives in
//! [`crate::federation`].

use crate::federation::pull_source;
use crate::tasks::ticker::ticker;
use sensei_store::pg_store::PgStore;

/// Spawned background task: every `interval_secs`, pull every pull-capable source.
pub fn run_pull_loop(pg: PgStore, interval_secs: u64) {
    tokio::spawn(async move {
        let client = crate::http::http_client();
        let mut tick = ticker(interval_secs);
        loop {
            tick.tick().await;
            let sources = match pg.list_knowledge_sources().await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error=%e, "federation: list sources failed");
                    continue;
                }
            };
            for src in sources
                .into_iter()
                .filter(|s| s.enabled && matches!(s.direction.as_str(), "pull" | "both"))
            {
                match pull_source(&pg, &client, &src).await {
                    Ok(st) if st.applied + st.tombstoned > 0 => {
                        tracing::info!(source=%src.name, applied=st.applied, tombstoned=st.tombstoned, "federation: pulled")
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(source=%src.name, error=%e, "federation: pull failed"),
                }
            }
            // C7: also pull each Dōjō membership's downstream artifacts into the
            // local inbox. Fully guarded — a dojo pull failure (or the membership
            // listing failing) must never break the rules pull above; log + move on.
            match pg.list_dojo_memberships().await {
                Ok(memberships) => {
                    for m in memberships.into_iter().filter(|m| m.enabled) {
                        match crate::collective::inbox::pull_membership(&pg, &m).await {
                            Ok(o) if o.inserted > 0 => {
                                tracing::info!(membership=%m.id, inserted=o.inserted, cursor=o.new_cursor, "dojo: pulled downstream artifacts")
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(membership=%m.id, error=%e, "dojo: downstream pull failed")
                            }
                        }
                    }
                }
                Err(e) => tracing::warn!(error=%e, "dojo: list memberships failed"),
            }
        }
    });
}
