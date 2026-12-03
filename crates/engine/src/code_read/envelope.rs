//! The `index` block every code-graph read carries (`add-code-read-provenance`
//! D1, D3, D4, D6): which checkout answered, and what the index has not seen.

use crate::code_read::scope::{CodeScope, ScopeReason};
use sensei_model::model::code_read::WatchState;

/// How far a read can be trusted, worst first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexState {
    /// The scope served has no parsed file at all.
    Unindexed,
    /// Files in the scope await indexing.
    Indexing,
    /// A returned file changed on disk after it was indexed.
    Stale,
    Complete,
}

/// A returned file whose disk copy is not the one indexed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleFile {
    /// Absolute path.
    pub file: String,
    pub indexed_mtime: i64,
    /// `None` when the file is gone from disk.
    pub disk_mtime: Option<i64>,
    /// Set when the file could not be checked; never dropped silently.
    pub error: Option<String>,
}

/// What the envelope is built from.
#[derive(Debug, Clone)]
pub struct IndexFacts<'a> {
    pub scope: &'a CodeScope,
    /// Pending files (absolute paths, `<dir>/**` for a whole folder), counted
    /// once each, and a sorted sample.
    pub pending_count: i64,
    pub pending_sample: Vec<String>,
    pub stale: Vec<StaleFile>,
    pub watch: Option<WatchState>,
    pub as_of: Option<chrono::DateTime<chrono::Utc>>,
    /// Files in the scope with a parse outcome.
    pub parsed_files: i64,
    /// Whether the read found anything.
    pub found: bool,
}

/// Files already returned whose disk mtime differs from their indexed one.
pub fn stale_files(files: &[(String, i64)]) -> Vec<StaleFile> {
    use sensei_model::fsutil::modified_ms;
    files
        .iter()
        .filter_map(|(file, indexed_mtime)| {
            let stale = |disk_mtime, error| StaleFile {
                file: file.clone(),
                indexed_mtime: *indexed_mtime,
                disk_mtime,
                error,
            };
            match std::fs::metadata(file).and_then(|m| modified_ms(&m)) {
                Ok(disk) if disk == *indexed_mtime => None,
                Ok(disk) => Some(stale(Some(disk), None)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(stale(None, None)),
                Err(e) => {
                    tracing::warn!(file = %file, error = %e, "code read: cannot check a returned file");
                    Some(stale(None, Some(e.to_string())))
                }
            }
        })
        .collect()
}

pub fn index_state(facts: &IndexFacts<'_>) -> IndexState {
    if facts.scope.folder_ids.is_empty() || facts.parsed_files == 0 {
        IndexState::Unindexed
    } else if facts.pending_count > 0 {
        IndexState::Indexing
    } else if !facts.stale.is_empty() {
        IndexState::Stale
    } else {
        IndexState::Complete
    }
}

/// The `index` block.
pub fn build(facts: &IndexFacts<'_>) -> serde_json::Value {
    let scope = facts.scope;
    let state = index_state(facts);
    let rel = |p: &str| relative_to(scope.checkout.as_deref(), p);
    let absent_is_unproven = !facts.found
        && (!scope.matched || matches!(state, IndexState::Indexing | IndexState::Unindexed));
    let mut block = serde_json::json!({
        "scope": scope_json(scope),
        "state": state,
        "pending": {
            "count":     facts.pending_count,
            "files":     facts.pending_sample.iter().map(|p| match rel(p).as_str() {
                "**" => WHOLE_CHECKOUT.to_string(),
                r => r.to_string(),
            }).collect::<Vec<_>>(),
            "truncated": facts.pending_count > facts.pending_sample.len() as i64,
        },
        "stale": facts.stale.iter().map(|s| serde_json::json!({
            "file":          rel(&s.file),
            "indexed_mtime": s.indexed_mtime,
            "disk_mtime":    s.disk_mtime,
            "error":         s.error,
        })).collect::<Vec<_>>(),
        "watcher": facts.watch,
        "as_of": facts.as_of.map(|t| t.to_rfc3339()),
        "absent_is_unproven": absent_is_unproven,
    });
    if absent_is_unproven {
        block["hint"] = serde_json::json!(absent_hint(facts, state));
    }
    block
}

/// The `scope` part of the block: what was asked, what answered, and why
/// they differ.
pub fn scope_json(scope: &CodeScope) -> serde_json::Value {
    serde_json::json!({
        "asked":    scope.asked,
        "served":   scope.served,
        "checkout": scope.checkout,
        "branch":   scope.branch,
        "kind":     scope.kind,
        "match":    scope.matched,
        "reason":   scope.reason,
        "fix":      scope.reason.map(|r| r.fix(&scope.asked, scope.asked_branch.as_deref())),
        "asked_branch": scope.asked_branch,
        "checkouts": scope.checkouts.iter()
            .map(|(path, branch)| serde_json::json!({ "path": path, "branch": branch }))
            .collect::<Vec<_>>(),
    })
}

/// Why "not found" does not mean "does not exist" here.
fn absent_hint(facts: &IndexFacts<'_>, state: IndexState) -> String {
    let scope = facts.scope;
    let whose = scope.checkout.as_deref().unwrap_or(&scope.served);
    let check = "search the files directly before concluding it does not exist";
    if scope.reason == Some(ScopeReason::NoCheckout) {
        format!(
            "nothing was searched: {} is in no checkout and no workspace is named; {check}",
            scope.asked
        )
    } else if !scope.matched {
        let branch = scope.branch.as_deref().unwrap_or("unknown branch");
        format!("not found in {whose} ({branch}), which is not your checkout; {check}")
    } else if state == IndexState::Unindexed {
        format!("{whose} has no indexed files yet; {check}")
    } else {
        format!(
            "not in the indexed files of {whose}; {} files there are not indexed yet; {check}",
            facts.pending_count
        )
    }
}

/// How a pending entry covering the whole checkout is listed.
pub const WHOLE_CHECKOUT: &str = "(the whole checkout: a folder-wide re-index is queued)";

/// `path` relative to `checkout` when it lies under it; otherwise unchanged.
fn relative_to(checkout: Option<&str>, path: &str) -> String {
    checkout
        .and_then(|c| path.strip_prefix(c))
        .and_then(|rest| rest.strip_prefix('/'))
        .map_or_else(|| path.to_string(), str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_read::scope::ScopeKind;

    fn scope(matched: bool) -> CodeScope {
        CodeScope {
            asked: "/r/lane".into(),
            served: if matched { "/r/lane".into() } else { "ws".into() },
            kind: if matched { ScopeKind::Worktree } else { ScopeKind::Workspace },
            checkout: Some(if matched { "/r/lane".into() } else { "/r/main".into() }),
            branch: Some(if matched { "fix/x".into() } else { "main".into() }),
            folder_ids: vec![uuid::Uuid::new_v4()],
            matched,
            reason: (!matched).then_some(ScopeReason::CheckoutNotDiscovered),
            asked_branch: None,
            checkouts: vec![],
        }
    }

    fn facts(s: &CodeScope) -> IndexFacts<'_> {
        IndexFacts {
            scope: s,
            pending_count: 0,
            pending_sample: vec![],
            stale: vec![],
            watch: Some(WatchState::Watching),
            as_of: None,
            parsed_files: 10,
            found: true,
        }
    }

    /// Breaking mutation: rank `stale` above `indexing` — a read during an
    /// initial index would say only that one file changed.
    #[test]
    fn the_state_is_the_worst_that_applies() {
        let s = scope(true);
        let mut f = facts(&s);
        assert_eq!(index_state(&f), IndexState::Complete);
        f.stale = vec![StaleFile {
            file: "/r/lane/a.rs".into(),
            indexed_mtime: 1,
            disk_mtime: Some(2),
            error: None,
        }];
        assert_eq!(index_state(&f), IndexState::Stale);
        f.pending_count = 3;
        assert_eq!(index_state(&f), IndexState::Indexing);
        f.parsed_files = 0;
        assert_eq!(index_state(&f), IndexState::Unindexed);
        let mut empty = scope(true);
        empty.folder_ids.clear();
        let mut g = facts(&empty);
        g.parsed_files = 0;
        assert_eq!(index_state(&g), IndexState::Unindexed, "no folder at all");
    }

    /// A folder-wide task on the checkout itself is entered as `<checkout>/**`;
    /// made relative it printed as a bare `**` (live 2026-11-30, the lane's
    /// queued `process_repo_files`), which reads as noise rather than as "the
    /// whole checkout is waiting for a re-index".
    ///
    /// Breaking mutation: relativize the root entry like any other — `**` again.
    #[test]
    fn a_whole_checkout_entry_says_so_in_words() {
        let s = scope(true);
        let mut f = facts(&s);
        f.pending_count = 2;
        f.pending_sample = vec!["/r/lane/**".into(), "/r/lane/sub/**".into()];
        let v = build(&f);
        assert_eq!(
            v["pending"]["files"],
            serde_json::json!([WHOLE_CHECKOUT, "sub/**"]),
            "the root entry is named; a subfolder keeps its glob"
        );
    }

    #[test]
    fn the_block_names_the_scope_and_what_is_pending() {
        let s = scope(true);
        let mut f = facts(&s);
        f.pending_count = 2840;
        f.pending_sample = vec!["/r/lane/src/a.rs".into(), "/r/lane/sub/**".into()];
        f.found = false;
        let v = build(&f);
        assert_eq!(v["scope"]["asked"], "/r/lane");
        assert_eq!(v["scope"]["served"], "/r/lane");
        assert_eq!(v["scope"]["checkout"], "/r/lane");
        assert_eq!(v["scope"]["branch"], "fix/x");
        assert_eq!(v["scope"]["kind"], "worktree");
        assert_eq!(v["scope"]["match"], true);
        assert!(v["scope"]["reason"].is_null());
        assert_eq!(v["state"], "indexing");
        assert_eq!(v["pending"]["count"], 2840);
        assert_eq!(
            v["pending"]["files"],
            serde_json::json!(["src/a.rs", "sub/**"]),
            "checkout-relative"
        );
        assert_eq!(v["pending"]["truncated"], true);
        assert_eq!(v["watcher"], "watching");
        assert_eq!(v["absent_is_unproven"], true, "nothing found while files await indexing");
        assert!(v["hint"].as_str().unwrap().contains("2840"), "{v}");
    }

    /// Breaking mutation: emit `match: true` for the fallback — the silent
    /// main-for-your-worktree answer this change exists to label.
    #[test]
    fn a_mismatch_says_whose_code_it_is_and_how_to_fix_it() {
        let s = scope(false);
        let v = build(&facts(&s));
        assert_eq!(v["scope"]["match"], false);
        assert_eq!(v["scope"]["checkout"], "/r/main");
        assert_eq!(v["scope"]["branch"], "main");
        assert_eq!(v["scope"]["reason"], "checkout_not_discovered");
        assert!(v["scope"]["fix"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(v["absent_is_unproven"], false, "found, and nothing pending");
    }

    /// Breaking mutation: leave `checkouts` out of the block — "no checkout has
    /// that branch" with nothing to pick from instead.
    #[test]
    fn a_branch_mismatch_lists_the_checkouts_to_pick_from() {
        let mut s = scope(false);
        s.reason = Some(ScopeReason::BranchNotCheckedOut);
        s.asked_branch = Some("feat/y".into());
        s.checkouts = vec![("/r/main".into(), Some("main".into())), ("/r/lane".into(), None)];
        let v = build(&facts(&s));
        assert_eq!(v["scope"]["asked_branch"], "feat/y");
        assert_eq!(v["scope"]["checkouts"][0]["path"], "/r/main");
        assert_eq!(v["scope"]["checkouts"][0]["branch"], "main");
        assert!(v["scope"]["checkouts"][1]["branch"].is_null());
        assert!(v["scope"]["fix"].as_str().unwrap().contains("feat/y"), "{v}");
    }

    /// Breaking mutation: treat `no_checkout` as an ordinary mismatch — the
    /// hint reads "not found in  (unknown branch)".
    #[test]
    fn a_read_from_no_checkout_hints_that_nothing_was_searched() {
        let s = CodeScope {
            asked: "/r".into(),
            served: String::new(),
            kind: ScopeKind::Workspace,
            checkout: None,
            branch: None,
            folder_ids: vec![],
            matched: false,
            reason: Some(ScopeReason::NoCheckout),
            asked_branch: None,
            checkouts: vec![],
        };
        let mut f = facts(&s);
        f.found = false;
        f.parsed_files = 0;
        let hint = build(&f)["hint"].as_str().unwrap().to_string();
        assert!(hint.contains("/r") && hint.contains("nothing was searched"), "{hint}");
        assert!(!hint.contains("unknown branch"), "{hint}");
    }

    /// Breaking mutation: compare seconds, or drop a vanished file — an edited
    /// file serves its old lines with no warning.
    #[test]
    fn a_returned_file_edited_or_deleted_since_indexing_is_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let kept = tmp.path().join("kept.rs");
        let edited = tmp.path().join("edited.rs");
        std::fs::write(&kept, "a").unwrap();
        std::fs::write(&edited, "b").unwrap();
        let ms = |p: &std::path::Path| sensei_model::fsutil::file_mtime_ms(p).unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let gone = tmp.path().join("gone.rs");
        let got =
            stale_files(&[(s(&kept), ms(&kept)), (s(&edited), ms(&edited) - 1), (s(&gone), 5)]);
        assert_eq!(
            got,
            vec![
                StaleFile {
                    file: s(&edited),
                    indexed_mtime: ms(&edited) - 1,
                    disk_mtime: Some(ms(&edited)),
                    error: None
                },
                StaleFile { file: s(&gone), indexed_mtime: 5, disk_mtime: None, error: None },
            ]
        );
    }
}
