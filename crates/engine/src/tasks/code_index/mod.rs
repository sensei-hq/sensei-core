//! The worker half of the indexer: everything that reads the indexer's inputs
//! from the store or writes its results back. The indexer itself takes data in
//! and returns data (architecture step 8); these modules run it and keep the
//! graph's tables.
//!
//! - `pipeline`: stages 1-3 (repositories, folders, files, manifests, libraries)
//!   and the per-file index-and-write, with the per-repo world it reads.
//! - `persist`: nodes, edges and call sites, and reading them back.
//! - `reconcile`: dropping what a file no longer states.
//! - `workspace`: the workspace a scanned repository belongs to.
//! - `community`: community detection over the stored graph.
//! - `ef_core`: the EF Core schema derived from stored C# symbols.
//! - `libraries`: a library's manifest and a dependency's library, written.

pub mod community;
pub mod ef_core;
pub mod libraries;
pub mod persist;
pub mod pipeline;
pub mod reconcile;
pub mod workspace;

#[cfg(test)]
mod tests {
    /// THE DAEMON READS KOTLIN WITH THE GRAMMAR THE WALK IS WRITTEN FOR.
    ///
    /// Two Kotlin grammars define the C symbol `tree_sitter_kotlin`:
    /// `tree-sitter-kotlin-ng` and the one `sensei-indexer`'s build script
    /// compiles from `crates/indexer/grammars/kotlin`. The linker keeps the
    /// first it meets, silently, and the walk reads the vendored one's node
    /// kinds. The indexer's own tests prove that for its test binary; this
    /// proves it for the daemon's.
    ///
    /// Breaking mutation: stop compiling the vendored grammar in
    /// `crates/indexer/build.rs` — `-ng` answers, and a `val` constructor
    /// parameter declares nothing.
    #[test]
    fn the_daemon_reads_kotlin_with_the_vendored_grammar() {
        let text = "package p\n\nclass User(val id: Int, name: String)\n";
        let source =
            sensei_indexer::lang::Source { package: "unnamed", module: "", path: "src/F.kt", text };
        let facts = sensei_indexer::lang::adapter_for_ext(".kt")
            .expect("kotlin has an adapter")
            .read(&source, &sensei_indexer::lang::TypeHomes::unknown())
            .expect("the fixture parses");
        let names: Vec<&str> = facts.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"id"), "a `val` parameter is a property: {names:?}");
    }
}
