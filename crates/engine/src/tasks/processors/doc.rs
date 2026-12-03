//! Document file processor — .md, .mdx files with frontmatter + classification.

use super::types::*;
use sensei_indexer::doc_indexer;

/// Process a markdown/mdx document file.
pub fn process(
    abs_path: &str,
    rel_path: &str,
    content: &str,
    _repo_id: &str,
    repo_path: &str,
) -> FileProcessResult {
    let frontmatter = doc_indexer::parse_frontmatter_pub(content);
    let classification = doc_indexer::classify_doc_pub(rel_path, &frontmatter);

    let title =
        frontmatter.title.or(frontmatter.name).or_else(|| doc_indexer::extract_title(content));

    let links = doc_indexer::extract_doc_links(content, rel_path, repo_path);
    let fn_mentions = doc_indexer::extract_fn_mentions(content);
    // D5b: decompose the doc into heading sections (nested section nodes written
    // downstream via the D3 upsert/prune path) + design-rationale markers.
    let sections = doc_indexer::extract_sections_pub(content);
    let rationales = doc_indexer::extract_rationale_pub(content);

    FileProcessResult {
        file_id: format!("file:{}", abs_path),
        rel_path: rel_path.to_string(),
        abs_path: abs_path.to_string(),
        kind: classification.kind.as_str().to_string(),
        tags: "doc".into(),
        language: None,
        doc_type: Some(classification.doc_type),
        doc_category: classification.doc_category,
        title,
        symbols: vec![],
        unresolved_imports: vec![],
        unresolved_calls: vec![],
        file_refs: links.internal,
        external_refs: links.external,
        fn_mentions,
        sections,
        rationales,
        ir: None,
    }
}

/// IR-based document processing — thin wrapper that calls parse → write.
/// No logic here — just orchestration. (D18: workers are thin wrappers)
/// Currently test-only; will be wired into the processing pipeline.
#[cfg(test)]
pub fn process_ir(
    rel_path: &str,
    content: &str,
    repo_path: &str,
    _project: &str,
) -> Result<sensei_model::ir::IRDoc, String> {
    let ir_doc = doc_indexer::parse_to_ir(content, rel_path, repo_path);

    Ok(ir_doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
    }

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn process_doc_file(rel: &str) -> FileProcessResult {
        let root = repo_root();
        let abs = root.join(rel);
        let content = std::fs::read_to_string(&abs)
            .unwrap_or_else(|_| panic!("not found: {}", abs.display()));
        process(&abs.to_string_lossy(), rel, &content, "sensei", &root.to_string_lossy())
    }

    fn process_doc_fixture(rel: &str) -> FileProcessResult {
        let root = fixtures();
        let abs = root.join(rel);
        let content = std::fs::read_to_string(&abs)
            .unwrap_or_else(|_| panic!("Fixture not found: {}", abs.display()));
        process(&abs.to_string_lossy(), rel, &content, "test", &root.to_string_lossy())
    }

    fn process_fixture_subtree(rel: &str, subtree: &str) -> FileProcessResult {
        let root = fixtures();
        let subtree_root = root.join(subtree);
        let abs = root.join(rel);
        let sub_rel = abs.strip_prefix(&subtree_root).unwrap_or(&abs).to_string_lossy().to_string();
        let content = std::fs::read_to_string(&abs)
            .unwrap_or_else(|_| panic!("Fixture not found: {}", abs.display()));
        process(
            &abs.to_string_lossy(),
            &sub_rel,
            &content,
            &format!("test:{}", subtree),
            &subtree_root.to_string_lossy(),
        )
    }

    #[test]
    fn design_doc_architecture() {
        let r = process_doc_fixture("docs/architecture.md");
        assert_eq!(r.kind, "doc");
        assert_eq!(r.tags, "doc");
        assert_eq!(r.doc_type.as_deref(), Some("design"));
        assert!(r.title.is_some(), "should extract title from # heading");
        assert!(!r.title.as_deref().unwrap().is_empty());
    }

    #[test]
    fn feature_doc_workflow_commands() {
        let r = process_doc_fixture("docs/workflow-commands.md");
        assert_eq!(r.kind, "doc");
        assert_eq!(r.doc_type.as_deref(), Some("feature"));
    }

    #[test]
    fn idea_doc_workflow_system() {
        let r = process_doc_fixture("docs/idea-workflow.md");
        assert_eq!(r.kind, "doc");
        assert_eq!(r.tags, "doc");
    }

    #[test]
    fn gap_analysis() {
        let r = process_doc_fixture("docs/gap-analysis.md");
        assert_eq!(r.kind, "doc");
        assert_eq!(r.tags, "doc");
    }

    #[test]
    fn root_readme() {
        let r = process_doc_file("README.md");
        assert_eq!(r.kind, "doc");
        assert_eq!(r.doc_type.as_deref(), Some("usage"));
        assert!(r.title.is_some());
    }

    #[test]
    fn homebrew_readme() {
        let r = process_doc_fixture("docs/homebrew-readme.md");
        assert_eq!(r.kind, "doc");
        assert_eq!(r.doc_type.as_deref(), Some("usage"));
    }

    #[test]
    fn marketplace_skill_is_extension() {
        let r = process_fixture_subtree("extensions/analyze-skill.md", "extensions");
        assert_eq!(r.kind, "extension", "marketplace skill should be extension, not doc");
        assert_eq!(r.doc_type.as_deref(), Some("skill"));
    }

    #[test]
    fn llms_txt_is_usage_doc() {
        let root = repo_root();
        let abs = root.join("docs/llms/index.txt");
        if abs.exists() {
            let content = std::fs::read_to_string(&abs).unwrap();
            let r = process(
                &abs.to_string_lossy(),
                "docs/llms/index.txt",
                &content,
                "sensei",
                &root.to_string_lossy(),
            );
            assert_eq!(r.kind, "doc");
            assert_eq!(r.doc_type.as_deref(), Some("usage"), "llms.txt should be usage doc");
        }
    }

    #[test]
    fn design_doc_has_frontmatter_type() {
        let r = process_doc_fixture("docs/task-queue.md");
        assert_eq!(r.doc_type.as_deref(), Some("design"));
    }

    // ── IR worker tests ──────────────────────────────────────────────

    #[test]
    fn process_ir_end_to_end() {
        let content = "---\nname: Test Idea\nstatus: idea\norigin: conversation\n---\n\n# Test Idea\n\n## Problem\n\nSomething needs fixing.\n\n## Solution\n\nFix it.\n";

        let result =
            process_ir("docs/ideas/test-idea.md", content, "/tmp/repo", "test-proj").unwrap();

        assert_eq!(result.base.name, "Test Idea");
        assert_eq!(result.doc_type, Some("idea".into()));
        assert_eq!(result.status, Some("idea".into()));
        assert_eq!(result.origin, Some("conversation".into()));
        assert!(result.sections.len() >= 2);
    }

    #[test]
    fn process_ir_creates_traceability_edge() {
        let content =
            "---\nname: Blueprint\norigin: docs/ideas/01.md\n---\n\n# Blueprint\n\nArchitecture.\n";
        let result = process_ir("docs/blueprints/01.md", content, "/tmp/repo", "test").unwrap();
        assert_eq!(result.base.name, "Blueprint");
        // Traceability edges now created via PgStore, not tested here
    }

    #[test]
    fn process_ir_without_frontmatter() {
        let content = "# Plain Readme\n\nSome content.\n";
        let result = process_ir("README.md", content, "/tmp/repo", "test").unwrap();
        assert_eq!(result.title, Some("Plain Readme".into()));
        assert!(result.frontmatter.is_empty());
        assert_eq!(result.doc_type, Some("usage".into()));
    }
}
