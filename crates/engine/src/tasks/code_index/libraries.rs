//! Writing what the library readers find into the store: a library's manifest
//! (its location, skills, agents and package grouping) and a dependency's
//! library. The readers (`sensei_indexer::libraries`) take paths and return data; this
//! is the worker half that keeps the `libraries` tables (architecture step 8).

use std::path::Path;

/// Ingest one library's `sensei.library.json` from a local root: capabilities,
/// declared packages, and — crucially — the PATH it was read from.
///
/// The single place manifest ingestion happens. It was previously inline in
/// `index_library`, which coupled it to doc indexing and to a transient
/// `LocalDir` source: a library with a manifest but no local docs never got its
/// skills, and nothing recorded where the manifest lived, so nothing could
/// re-read it. Measured before this: rokkit had 4 of 5 skills and 2 of 3 agents
/// (both missing files present on disk), dbd and kavach had none at all, and
/// `libraries.local_path` was empty on all 1,121 rows.
///
/// Storing `local_path` FIRST is deliberate: if a later step fails, the location
/// is still recorded and a refresh can retry. Losing the location is the failure
/// that made this unfixable without being handed the path again.
///
/// Returns `(skills, agents, packages)` counts. `None` when there is no manifest
/// or it is malformed — never a partial claim of success.
pub async fn ingest_manifest_at(
    pg: &sensei_store::pg_store::PgStore,
    library_id: &uuid::Uuid,
    root: &Path,
) -> Option<(u32, u32, u64)> {
    let m = sensei_indexer::libraries::read_manifest(root)?;

    // The location first — see above.
    if let Err(e) = pg.set_library_local_path(library_id, &root.to_string_lossy()).await {
        tracing::warn!(error = %e, root = %root.display(), "ingest_manifest: set_library_local_path failed");
    }
    if let Some(url) = &m.repository
        && let Err(e) = pg.set_library_repository_url(library_id, url).await
    {
        tracing::warn!(error = %e, root = %root.display(), "ingest_manifest: set_library_repository_url failed");
    }

    let (ns, na) = match write_capabilities(pg, library_id, &m).await {
        Ok(counts) => counts,
        Err(e) => {
            tracing::warn!(error = %e, root = %root.display(), "ingest_manifest: replace_library_capabilities failed");
            (0, 0)
        }
    };

    // THE GROUPING, from two sources with DISTINCT provenance (S2, S4).
    //
    // `source` is not decoration: a manifest is the library speaking about
    // itself, a `workspaces` array is the same repo declaring it elsewhere,
    // and a user grouping is a local judgement. They differ in authority and
    // must stay distinguishable forever. `replace_library_packages` is
    // whole-set PER SOURCE, so the two coexist without clobbering.
    let mut np = match pg.replace_library_packages(library_id, "manifest", &m.packages).await {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!(error = %e, root = %root.display(), "ingest_manifest: replace_library_packages failed");
            0
        }
    };

    // Measured: none of rokkit's, kavach's or dbd's manifests declares
    // `packages`, so without this the grouping stays empty and the
    // node -> package -> library chain is unwalkable. Asked unconditionally
    // rather than only when the manifest is silent: a member added to the
    // workspace after the manifest was written should still group, and the
    // per-source replace keeps the manifest's own claims intact.
    // Members PLUS the workspace root's own package. A root is not in its own
    // member list, so without this `dbd-cli` — publishable and named unlike
    // its library — grouped under nothing and a dependency on it reached no
    // library at all. `private` still decides: rokkit's root (`rokkit`) and
    // kavach's (`kavach-workspace`) are both private container names and stay
    // out.
    let mut members = sensei_indexer::adapters::manifest::members::detect_workspace_members(root);
    members.extend(
        sensei_indexer::adapters::manifest::registered_adapters()
            .iter()
            .filter_map(|a| a.root_package(root)),
    );
    let from_workspace = sensei_indexer::libraries::group_from_workspace(&members);
    if !from_workspace.is_empty() {
        match pg.replace_library_packages(library_id, "workspace", &from_workspace).await {
            Ok(n) => np += n,
            Err(e) => {
                tracing::warn!(error = %e, root = %root.display(), "ingest_manifest: replace_library_packages(workspace) failed");
            }
        }
    }

    Some((ns, na, np))
}

/// A manifest's skills and agents, replacing what the manifest said before.
async fn write_capabilities(
    pg: &sensei_store::pg_store::PgStore,
    library_id: &uuid::Uuid,
    m: &sensei_indexer::libraries::ResolvedManifest,
) -> Result<(u32, u32), String> {
    pg.replace_library_capabilities(
        library_id,
        &sensei_store::pg_store::LibraryCapabilities {
            source: "manifest",
            version_range: Some(&m.version),
            skills: &m.skills,
            agents: &m.agents,
        },
    )
    .await
}

/// Register a dependency's library from the manifest its repository ships
/// (#341): the library, its skills and agents, the packages the manifest names
/// and the ones that led here (source `dependency`), and its repository. Its
/// docs are not read here — they are a separate fetch.
pub async fn register_dependency_library(
    pg: &sensei_store::pg_store::PgStore,
    dep: &sensei_indexer::libraries::dependencies::DependencyRepo,
    m: &sensei_indexer::libraries::ResolvedManifest,
) -> Result<uuid::Uuid, String> {
    let id = pg
        .upsert_library(&sensei_store::pg_store::LibraryRow {
            name: &m.library,
            ecosystem: m.ecosystem.as_deref().unwrap_or(&dep.ecosystem),
            version: m.documents.as_deref(),
            description: None,
            source_type: None,
            base_url: m.site.as_deref(),
        })
        .await?;
    write_capabilities(pg, &id, m).await?;
    pg.replace_library_packages(&id, "manifest", &m.packages).await?;
    // Those the manifest does not already name: a package has one row, and a
    // second writer would take the manifest's claim over.
    let led_here: Vec<String> =
        dep.packages.iter().filter(|p| !m.packages.contains(p)).cloned().collect();
    pg.replace_library_packages(&id, "dependency", &led_here).await?;
    pg.set_library_repository_url(&id, &dep.url()).await?;
    Ok(id)
}

/// Register a library discovered from its site's `.well-known` manifest
/// when the manifest names no repository (issue #21): the library, its
/// capabilities, and the packages it names. No repository is recorded —
/// there is none to read docs from — and the site is its base URL.
pub async fn register_site_library(
    pg: &sensei_store::pg_store::PgStore,
    site: &str,
    m: &sensei_indexer::libraries::ResolvedManifest,
) -> Result<uuid::Uuid, String> {
    let id = pg
        .upsert_library(&sensei_store::pg_store::LibraryRow {
            name: &m.library,
            ecosystem: m.ecosystem.as_deref().unwrap_or("docs"),
            version: m.documents.as_deref(),
            description: None,
            source_type: None,
            base_url: Some(m.site.as_deref().unwrap_or(site)),
        })
        .await?;
    write_capabilities(pg, &id, m).await?;
    pg.replace_library_packages(&id, "manifest", &m.packages).await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use sensei_indexer::libraries::registry::{HttpVersionSource, VersionSource};

    /// The WHOLE S8 path against a live registry: fetch, extract, persist.
    ///
    /// `#[ignore]` — network + database. The unit tests cover the parse and the
    /// writer separately; this is the one that proves they are connected, which
    /// is the failure mode this plan keeps hitting (a capability built and
    /// never reached).
    ///
    /// `cargo test -p senseid --bin senseid s8_end_to_end -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn s8_end_to_end_a_real_lookup_persists_a_repository_url() {
        let pg = sensei_store::pg_store::PgStore::connect_test().await.expect("connect");
        let lib = pg
            .upsert_library(&sensei_store::pg_store::LibraryRow {
                name: "_test:s8",
                ecosystem: "cargo",
                version: Some("1.0.0"),
                description: None,
                source_type: None,
                base_url: None,
            })
            .await
            .expect("library");

        // The production source, no stub: one real request to crates.io.
        let info = HttpVersionSource
            .latest("cargo", "serde", None)
            .await
            .expect("crates.io returned nothing — network down, or the shape moved");
        assert!(!info.version.is_empty());
        assert!(info.urls.repository.is_some(), "the response carried no repository URL");

        pg.set_library_urls(&lib, &info.urls).await.expect("persist");

        let row: (Option<String>, Option<String>) = sqlx_core::query_as::query_as(
            "SELECT repository_url, homepage_url FROM sensei.libraries WHERE id = $1",
        )
        .bind(lib)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        println!("persisted repository_url={:?} homepage_url={:?}", row.0, row.1);
        assert_eq!(row.0, info.urls.repository);

        pg.delete_library(&lib).await.ok();
    }
}
