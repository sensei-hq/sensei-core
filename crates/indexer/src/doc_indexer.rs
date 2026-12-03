use std::collections::HashSet;
use std::path::Path;

use sensei_model::model::sdlc::framework;
use sensei_model::types::NodeKind;

/// Frontmatter parsed from YAML between --- fences.
#[derive(Default, serde::Deserialize)]
pub struct DocFrontmatter {
    #[serde(rename = "type")]
    pub doc_type: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, rename = "description")]
    pub _description: Option<String>,
}

/// Classification result for a doc/extension file.
pub struct DocClassification {
    pub kind: NodeKind,               // Doc or Extension
    pub doc_type: String, // requirement, design, feature, usage, changelog, extension, doc
    pub doc_category: Option<String>, // sub-category from frontmatter
}

/// Index documentation files (.md, .mdx) into the graph.
/// Classifies docs by frontmatter + path heuristics.
/// Marketplace files (skills/commands/plugins) are classified as extensions.
/// Public wrapper for use by task handlers.
pub fn parse_frontmatter_pub(content: &str) -> DocFrontmatter {
    parse_frontmatter(content)
}
pub fn classify_doc_pub(rel_path: &str, fm: &DocFrontmatter) -> DocClassification {
    classify_doc(rel_path, fm)
}
#[allow(dead_code)] // TODO: wire up traceability edge creation
pub fn create_traceability_edges_pub(_repo_id: &str) -> Result<(), String> {
    Ok(())
}

/// Parse YAML frontmatter from between --- fences.
fn parse_frontmatter(content: &str) -> DocFrontmatter {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return DocFrontmatter::default();
    }
    // Find the closing ---
    let after_first = &trimmed[3..];
    if let Some(end) = after_first.find("\n---") {
        let yaml = &after_first[..end];
        serde_yaml::from_str(yaml).unwrap_or_default()
    } else {
        DocFrontmatter::default()
    }
}

/// Classify a doc by frontmatter type field, then path heuristics.
fn classify_doc(rel_path: &str, frontmatter: &DocFrontmatter) -> DocClassification {
    // 1. Frontmatter type takes priority
    if let Some(ref ft) = frontmatter.doc_type {
        let ft_lower = ft.to_lowercase();
        let kind = if ft_lower == "extension"
            || ft_lower == "skill"
            || ft_lower == "command"
            || ft_lower == "plugin"
        {
            NodeKind::Extension
        } else {
            NodeKind::Doc
        };
        return DocClassification {
            kind,
            doc_type: ft_lower,
            doc_category: frontmatter.category.clone(),
        };
    }

    // 2. Path-based heuristics
    let lower = rel_path.to_lowercase();

    // Marketplace files are extensions, not docs
    // Matches both "marketplace/skills/..." (parent repo) and "skills/..." (subtree repo)
    if lower.starts_with("marketplace/skills/")
        || lower.starts_with("marketplace/commands/")
        || lower.starts_with("marketplace/plugins/")
        || lower.starts_with("marketplace/hooks/")
        || lower.starts_with("skills/")
        || lower.starts_with("commands/")
        || lower.starts_with("plugins/")
        || lower.starts_with("hooks/")
    {
        let sub = if lower.contains("/skills/") {
            "skill"
        } else if lower.contains("/commands/") {
            "command"
        } else if lower.contains("/plugins/") {
            "plugin"
        } else {
            "hook"
        };
        return DocClassification {
            kind: NodeKind::Extension,
            doc_type: "extension".into(),
            doc_category: Some(sub.into()),
        };
    }

    // Requirement docs
    if lower.contains("requirement")
        || lower.contains("/prd")
        || framework::in_requirement_dir(&lower)
    {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "requirement".into(),
            doc_category: frontmatter.category.clone(),
        };
    }

    // Design docs
    if lower.contains("/design/")
        || lower.contains("architecture")
        || lower.contains("/adr/")
        || lower.contains("/plans/")
        || framework::in_spec_dir(&lower) && lower.contains("design")
    {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "design".into(),
            doc_category: frontmatter.category.clone(),
        };
    }

    // Feature specs
    if lower.contains("/features/") || lower.contains("/specs/") || framework::in_spec_dir(&lower) {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "feature".into(),
            doc_category: frontmatter.category.clone(),
        };
    }

    // Usage / overview
    if lower.contains("readme")
        || lower.contains("llms")
        || lower.contains("/guide/")
        || lower.contains("/usage/")
    {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "usage".into(),
            doc_category: frontmatter.category.clone(),
        };
    }

    // API specs
    if lower.contains("/api/") || lower.contains("openapi") || lower.contains("swagger") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "api-spec".into(),
            doc_category: frontmatter.category.clone(),
        };
    }

    // Changelog
    if lower.contains("changelog") || lower.contains("release") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "changelog".into(),
            doc_category: None,
        };
    }

    // Roadmap
    if lower.contains("/roadmap/") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "design".into(),
            doc_category: Some("roadmap".into()),
        };
    }

    // Sensei workflow phases
    if lower.contains("/ideas/") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "idea".into(),
            doc_category: Some("idea".into()),
        };
    }
    if lower.contains("/analysis/") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "analysis".into(),
            doc_category: Some("analysis".into()),
        };
    }
    if lower.contains("/blueprints/") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "blueprint".into(),
            doc_category: Some("blueprint".into()),
        };
    }
    if lower.contains("/experiments/") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "experiment".into(),
            doc_category: Some("experiment".into()),
        };
    }

    // Operations
    if lower.contains("runbook") || lower.contains("/ops/") {
        return DocClassification {
            kind: NodeKind::Doc,
            doc_type: "operations".into(),
            doc_category: None,
        };
    }

    // Default
    DocClassification { kind: NodeKind::Doc, doc_type: "doc".into(), doc_category: None }
}

// Create traceability edges between doc stages.
// SPECIFIES: requirement → design (matched by shared path segments)
// IMPLEMENTS: design → code module (matched by module names in doc content)

/// Parse a markdown file into an IRDoc.
/// This is the doc adapter's parse() implementation.
#[cfg(any(test, feature = "test-support"))]
pub fn parse_to_ir(content: &str, rel_path: &str, repo_path: &str) -> sensei_model::ir::IRDoc {
    let fm = parse_frontmatter(content);
    let classification = classify_doc(rel_path, &fm);
    let title = fm.name.clone().or_else(|| fm.title.clone()).or_else(|| extract_title(content));
    let sections = extract_sections(content);
    let code_blocks = extract_code_blocks(content);
    let file_refs = extract_file_refs(content, repo_path);
    let fn_mentions = extract_fn_mentions(content);
    let doc_refs = extract_doc_refs(content);

    // Build raw frontmatter HashMap
    let mut frontmatter = std::collections::HashMap::new();
    if let Some(ref v) = fm.name {
        frontmatter.insert("name".into(), v.clone());
    }
    if let Some(ref v) = fm.title {
        frontmatter.insert("title".into(), v.clone());
    }
    if let Some(ref v) = fm.doc_type {
        frontmatter.insert("type".into(), v.clone());
    }
    if let Some(ref v) = fm.category {
        frontmatter.insert("category".into(), v.clone());
    }
    if let Some(ref v) = fm._description {
        frontmatter.insert("description".into(), v.clone());
    }
    // Also extract additional frontmatter fields we haven't typed
    extract_raw_frontmatter(content, &mut frontmatter);

    // Infer category from path if not in frontmatter
    let category =
        classification.doc_category.clone().or_else(|| infer_category_from_path(rel_path));

    // Infer extension
    let ext = std::path::Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e));

    sensei_model::ir::IRDoc {
        base: sensei_model::ir::IRBase {
            name: title.clone().unwrap_or_else(|| {
                std::path::Path::new(rel_path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default()
            }),
            file: rel_path.into(),
            line_start: 0,
            line_end: content.lines().count() as u32,
            extension: ext,
            language: Some("markdown".into()),
            node_type: Some("doc".into()),
            category,
            tags: vec!["doc".into()],
            ..Default::default()
        },
        doc_type: Some(classification.doc_type),
        frontmatter,
        status: fm
            .doc_type
            .as_deref()
            .and(None) // status not in DocFrontmatter yet — use raw
            .or_else(|| extract_frontmatter_field(content, "status")),
        origin: extract_frontmatter_field(content, "origin"),
        description: fm._description.clone(),
        date: extract_frontmatter_field(content, "date"),
        title,
        sections,
        code_blocks,
        file_references: file_refs,
        symbol_references: fn_mentions,
        doc_references: doc_refs,
    }
}

/// Public wrapper (D5b): extract a doc's heading sections for the production doc
/// processor. Each `IRSection` carries the heading text, level, and line span —
/// the input to the nested `section` node tree written via the D3 upsert/prune path.
pub fn extract_sections_pub(content: &str) -> Vec<sensei_model::ir::IRSection> {
    extract_sections(content)
}

/// D5b: extract design-rationale markers (NOTE/WHY/HACK/TODO/IMPORTANT) from a
/// file's text — each becomes a `rationale` node (the "why" the graph was
/// missing). Matches an UPPERCASE marker at a word boundary, so `NOTE_CONST` or
/// lowercase prose "note" don't trigger it, and captures the marker + trailing
/// text on that line (trimming comment punctuation).
pub fn extract_rationale_pub(content: &str) -> Vec<sensei_model::ir::IRRationale> {
    const MARKERS: [&str; 5] = ["NOTE", "WHY", "HACK", "TODO", "IMPORTANT"];
    let mut out = Vec::new();
    for (i, line) in content.lines().enumerate() {
        // First marker on the line wins (one rationale per line).
        if let Some((marker, pos)) = MARKERS
            .iter()
            .filter_map(|m| find_marker_word(line, m).map(|p| (*m, p)))
            .min_by_key(|(_, p)| *p)
        {
            let text: String =
                line[pos..].trim_end_matches(['-', '>', '*', '/', ' ']).chars().take(200).collect();
            out.push(sensei_model::ir::IRRationale {
                marker: marker.to_string(),
                text: text.trim().to_string(),
                line: (i + 1) as u32,
            });
        }
    }
    out
}

/// Byte offset of `marker` in `line` as a standalone word (bounded by non-word
/// chars), or `None`. Case-sensitive — only an UPPERCASE marker counts.
fn find_marker_word(line: &str, marker: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut start = 0;
    while let Some(rel) = line[start..].find(marker) {
        let pos = start + rel;
        let before_ok = pos == 0 || !is_word_byte(bytes[pos - 1]);
        let after = pos + marker.len();
        let after_ok = after >= bytes.len() || !is_word_byte(bytes[after]);
        if before_ok && after_ok {
            return Some(pos);
        }
        start = pos + marker.len();
    }
    None
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Extract sections split by headings.
fn extract_sections(content: &str) -> Vec<sensei_model::ir::IRSection> {
    let lines: Vec<&str> = content.lines().collect();
    // YAML frontmatter is metadata, not content: skip the fenced block so a
    // `---` fence never reads as a heading adornment.
    let mut start = 0;
    if lines.first().is_some_and(|l| l.trim() == "---")
        && let Some(end) = lines.iter().skip(1).position(|l| l.trim() == "---")
    {
        start = end + 2;
    }
    let mut sections = Vec::new();
    let mut current_heading: Option<(String, u8, u32)> = None;

    let mut i = start;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        // rst underline adornment: a text line capped by a run of one
        // punctuation char at least as long (setext `===`/`---` included —
        // valid markdown too, same reading).
        let found = if !trimmed.is_empty()
            && parse_heading(trimmed).is_none()
            && let Some(next) = lines.get(i + 1).map(|l| l.trim())
            && let Some(level) = adornment_level(next)
            && next.len() >= trimmed.len()
        {
            i += 1; // the adornment line is consumed with its text
            Some((level, trimmed.to_string(), i - 1))
        } else {
            parse_heading(trimmed).map(|(level, text)| (level, text, i))
        };
        if let Some((level, text, at)) = found {
            // Close previous section
            if let Some((heading, lvl, start)) = current_heading.take() {
                let end = at as u32;
                let preview = make_preview(&lines, start as usize + 1, end as usize);
                sections.push(sensei_model::ir::IRSection {
                    heading,
                    level: lvl,
                    line_start: start + 1,
                    line_end: end,
                    content_preview: preview,
                });
            }
            current_heading = Some((text, level, at as u32));
        }
        i += 1;
    }

    // Close last section
    if let Some((heading, level, start)) = current_heading {
        let end = lines.len() as u32;
        let preview = make_preview(&lines, start as usize + 1, end as usize);
        sections.push(sensei_model::ir::IRSection {
            heading,
            level,
            line_start: start + 1,
            line_end: end,
            content_preview: preview,
        });
    }

    sections
}

fn parse_heading(line: &str) -> Option<(u8, String)> {
    for (n, prefix) in [(6, "######"), (5, "#####"), (4, "####"), (3, "###"), (2, "##"), (1, "# ")]
    {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some((n, rest.trim().into()));
        }
    }
    // Asciidoc: `= ` is H1 through `====== ` H6.
    let run = line.bytes().take_while(|&b| b == b'=').count();
    if (1..=6).contains(&run) && line.as_bytes().get(run) == Some(&b' ') {
        return Some((run as u8, line[run + 1..].trim().into()));
    }
    None
}

/// An rst underline adornment's level: one repeated punctuation char.
/// `=` is the title, then `-`, `~`, `^`, `"`; anything else runs deepest.
fn adornment_level(line: &str) -> Option<u8> {
    let mut chars = line.chars();
    let first = chars.next()?;
    if !"=-~^\"#*+".contains(first) || chars.any(|c| c != first) {
        return None;
    }
    Some(match first {
        '=' => 1,
        '-' => 2,
        '~' => 3,
        '^' => 4,
        '"' => 5,
        _ => 6,
    })
}

fn make_preview(lines: &[&str], start: usize, end: usize) -> Option<String> {
    let text: String = lines
        .get(start..end.min(lines.len()))
        .map(|s| s.join("\n"))
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    if text.trim().is_empty() { None } else { Some(text.trim().into()) }
}

/// Extract code blocks with language tags.
#[cfg(any(test, feature = "test-support"))]
fn extract_code_blocks(content: &str) -> Vec<sensei_model::ir::IRCodeBlock> {
    let lines: Vec<&str> = content.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim();
            let lang = if lang.is_empty() { None } else { Some(lang.to_string()) };
            let start = i as u32 + 1;
            i += 1;
            let mut block_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                block_lines.push(lines[i]);
                i += 1;
            }
            let end = i as u32;
            let content_str = block_lines.join("\n");
            if !content_str.trim().is_empty() {
                blocks.push(sensei_model::ir::IRCodeBlock {
                    language: lang,
                    content: content_str,
                    line_start: start + 1,
                    line_end: end,
                });
            }
        }
        i += 1;
    }

    blocks
}

/// Extract doc-to-doc references from markdown links.
#[cfg(any(test, feature = "test-support"))]
fn extract_doc_refs(content: &str) -> Vec<String> {
    let mut refs = HashSet::new();
    // Match [text](path.md) style links
    for line in content.lines() {
        let mut remaining = line;
        while let Some(start) = remaining.find("](") {
            let after = &remaining[start + 2..];
            if let Some(end) = after.find(')') {
                let path = &after[..end];
                if (path.ends_with(".md") || path.ends_with(".txt"))
                    && !path.starts_with("http")
                    && path.len() < 200
                {
                    // Normalize: strip leading ./ and ../
                    let normalized = path.trim_start_matches("./");
                    refs.insert(normalized.to_string());
                }
                remaining = &after[end..];
            } else {
                break;
            }
        }
    }
    refs.into_iter().collect()
}

/// Extract a specific frontmatter field by name from raw content.
#[cfg(any(test, feature = "test-support"))]
fn extract_frontmatter_field(content: &str, field: &str) -> Option<String> {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return None;
    }
    let after_first = &trimmed[3..];
    let end = after_first.find("\n---")?;
    let yaml = &after_first[..end];
    for line in yaml.lines() {
        let line = line.trim();
        if line.starts_with(&format!("{}:", field)) {
            let val = line[field.len() + 1..].trim();
            if val.is_empty() {
                return None;
            }
            return Some(val.to_string());
        }
    }
    None
}

/// Extract all raw frontmatter key-value pairs.
#[cfg(any(test, feature = "test-support"))]
fn extract_raw_frontmatter(content: &str, map: &mut std::collections::HashMap<String, String>) {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return;
    }
    let after_first = &trimmed[3..];
    if let Some(end) = after_first.find("\n---") {
        let yaml = &after_first[..end];
        for line in yaml.lines() {
            let line = line.trim();
            if let Some(colon_pos) = line.find(':') {
                let key = line[..colon_pos].trim().to_string();
                let val = line[colon_pos + 1..].trim().to_string();
                if !key.is_empty() && !val.is_empty() && !key.contains(' ') {
                    map.entry(key).or_insert(val);
                }
            }
        }
    }
}

/// Infer category from path.
#[cfg(any(test, feature = "test-support"))]
fn infer_category_from_path(rel_path: &str) -> Option<String> {
    let lower = rel_path.to_lowercase();
    if lower.contains("/ideas/") {
        Some("idea".into())
    } else if lower.contains("/analysis/") {
        Some("analysis".into())
    } else if lower.contains("/blueprints/") {
        Some("blueprint".into())
    } else if lower.contains("/experiments/") {
        Some("experiment".into())
    } else if lower.contains("/plans/") {
        Some("plan".into())
    } else if lower.contains("/design/") {
        Some("design".into())
    } else if lower.contains("/features/") {
        Some("feature".into())
    } else if lower.contains("/reference/") {
        Some("reference".into())
    } else {
        None
    }
}

/// Extract the first H1 title — markdown, asciidoc, or rst underlined.
pub fn extract_title(content: &str) -> Option<String> {
    extract_sections(content).into_iter().find(|s| s.level == 1).map(|s| s.heading)
}

/// Extract file path references from markdown content — from INSIDE backticks
/// only, and repo-relative only.
///
/// Two defects lived here, and both produced edges rather than dropping them:
///
/// * **No backtick parity.** This iterated every `split('`')` segment, so prose
///   OUTSIDE backticks was scanned as code, while the sibling
///   [`extract_fn_mentions`] filtered `i % 2 == 1` correctly. The no-space rule
///   masked most of it, which is why the original test passed either way.
///
/// * **Absolute specifiers.** `Path::join` REPLACES the whole path when its
///   argument is absolute, so `repo.join("/")` is `/` — which exists, and got
///   inserted. MEASURED live: 2,038 edges targeting literally `/` and 53,018
///   targeting absolute paths, including machine-specific ones like
///   `/abs/path/to/some-repo/src/`, which leak a local filesystem
///   layout into the graph and cannot be a reference to anything IN the repo.
///   A doc reference is repo-relative by definition, so an absolute specifier is
///   rejected rather than silently re-rooted.
#[cfg(any(test, feature = "test-support"))]
pub fn extract_file_refs(content: &str, repo_path: &str) -> Vec<String> {
    // Test-only back-compat: the old backtick-only entry, kept so the
    // defect-history tests below keep pinning their cases verbatim.
    // Production calls `extract_doc_links`.
    extract_doc_links(content, "", repo_path).internal
}

/// A doc's link targets, split (#246): repo-relative paths that exist in
/// the checkout, and external URLs kept by name.
pub struct DocLinks {
    pub internal: Vec<String>,
    pub external: Vec<String>,
}

/// Every link a doc makes, in every syntax we index: backticked paths
/// (rst's double-backtick literals normalized to single), markdown
/// `[text](target)`, rst `` `text <target>`_ ``, asciidoc `link:`/`xref:`.
/// Each target resolves repo-root first — a hit there keeps the meaning
/// `extract_file_refs` always gave it — then against the doc's own dir.
/// Anchors strip; absolute paths, root escapes, and broken links resolve to
/// nothing; URLs stay named externals.
pub fn extract_doc_links(content: &str, rel_path: &str, repo_path: &str) -> DocLinks {
    let mut raws: Vec<String> = Vec::new();
    let normalized = content.replace("``", "`");
    for (i, cap) in normalized.split('`').enumerate() {
        if i % 2 == 0 {
            continue;
        }
        let trimmed = cap.trim();
        if trimmed.contains('/') && !trimmed.contains(' ') && trimmed.len() < 200 {
            raws.push(trimmed.to_string());
        }
    }
    raws.extend(markdown_link_targets(content));
    raws.extend(rst_link_targets(content));
    raws.extend(adoc_link_targets(content));

    let repo = Path::new(repo_path);
    let canonical_repo = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let doc_dir = repo.join(Path::new(rel_path).parent().unwrap_or_else(|| Path::new("")));
    let mut internal = HashSet::new();
    let mut external = HashSet::new();
    for raw in raws {
        match resolve_doc_target(&doc_dir, &canonical_repo, repo, &raw) {
            Resolved::Internal(path) => {
                internal.insert(path);
            }
            Resolved::External(url) => {
                external.insert(url);
            }
            Resolved::Nowhere => {}
        }
    }
    let mut internal: Vec<String> = internal.into_iter().collect();
    internal.sort();
    let mut external: Vec<String> = external.into_iter().collect();
    external.sort();
    DocLinks { internal, external }
}

enum Resolved {
    Internal(String),
    External(String),
    Nowhere,
}

fn resolve_doc_target(doc_dir: &Path, canonical_repo: &Path, repo: &Path, raw: &str) -> Resolved {
    let target = raw.split('#').next().unwrap_or("").trim();
    if target.is_empty() || target.contains(' ') || target.len() >= 200 {
        return Resolved::Nowhere;
    }
    if target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
        || target.starts_with("ftp://")
    {
        return Resolved::External(target.to_string());
    }
    if target.starts_with('/') {
        return Resolved::Nowhere;
    }
    // Repo-root first (existing meanings never shift), then the doc's dir.
    for base in [repo, doc_dir] {
        let candidate = base.join(target);
        if !candidate.exists() {
            continue;
        }
        let Ok(canonical) = candidate.canonicalize() else { continue };
        if !canonical.starts_with(canonical_repo) {
            continue;
        }
        if let Ok(rel) = canonical.strip_prefix(canonical_repo) {
            return Resolved::Internal(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Resolved::Nowhere
}

/// Markdown `[text](target)` link targets, raw (anchors intact).
fn markdown_link_targets(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let mut remaining = line;
        while let Some(start) = remaining.find("](") {
            let after = &remaining[start + 2..];
            let Some(end) = after.find(')') else { break };
            out.push(after[..end].to_string());
            remaining = &after[end..];
        }
    }
    out
}

/// rst `` `text <target>`_ `` link targets.
fn rst_link_targets(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = content;
    while let Some(open) = rest.find('`') {
        rest = &rest[open + 1..];
        let (Some(lt), Some(gt), Some(close)) = (rest.find('<'), rest.find('>'), rest.find("`_"))
        else {
            continue;
        };
        if lt < gt && gt < close {
            out.push(rest[lt + 1..gt].to_string());
            rest = &rest[close + 2..];
        }
    }
    out
}

/// Asciidoc `link:target[text]` and `xref:target[text]` targets.
fn adoc_link_targets(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        for prefix in ["link:", "xref:"] {
            let mut rest = line;
            while let Some(at) = rest.find(prefix) {
                rest = &rest[at + prefix.len()..];
                if let Some(end) = rest.find('[') {
                    out.push(rest[..end].to_string());
                    rest = &rest[end..];
                } else {
                    break;
                }
            }
        }
    }
    out
}

/// Extract function mentions: `functionName` in backticks.
pub fn extract_fn_mentions(content: &str) -> Vec<String> {
    let mut names = HashSet::new();
    let parts: Vec<&str> = content.split('`').collect();
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 1 {
            let trimmed = part.trim();
            // A leading digit is rejected because no identifier in any indexed
            // language may start with one — a language rule, not a denylist.
            // Without it any backticked number became a "function mention":
            // MEASURED 4,342 live edges targeting things like `429`. Identifiers
            // that merely CONTAIN digits (`parseV2`) still pass.
            if !trimmed.contains('/')
                && !trimmed.contains(' ')
                && !trimmed.contains('.')
                && trimmed.len() > 1
                && trimmed.len() < 50
                && !trimmed.starts_with(|c: char| c.is_ascii_digit())
                && trimmed.chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                names.insert(trimmed.to_string());
            }
        }
    }
    names.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_title_from_h1() {
        assert_eq!(extract_title("# Hello World\nsome text"), Some("Hello World".to_string()));
        assert_eq!(extract_title("no heading here"), None);
        assert_eq!(extract_title("## Not H1"), None);
    }

    /// #246: asciidoc headings decompose like markdown's (`= Title` is H1).
    #[test]
    fn asciidoc_headings_become_sections() {
        let secs = extract_sections_pub("= Guide\n\n== Setup\n\nbody\n");
        assert_eq!(
            secs.iter().map(|s| (s.heading.as_str(), s.level)).collect::<Vec<_>>(),
            [("Guide", 1), ("Setup", 2)]
        );
        assert_eq!(extract_title("= Guide\n\nbody\n"), Some("Guide".to_string()));
    }

    /// #246: rst underline adornments decompose (`===` is H1, `---` H2).
    /// The adornment must be one repeated char at least as long as the text;
    /// a `---` with no text above it (frontmatter fence) is not a heading.
    #[test]
    fn rst_underline_headings_become_sections() {
        let secs = extract_sections_pub("Guide\n=====\n\nSetup\n-----\n\nbody\n");
        assert_eq!(
            secs.iter().map(|s| (s.heading.as_str(), s.level)).collect::<Vec<_>>(),
            [("Guide", 1), ("Setup", 2)]
        );
        assert_eq!(extract_title("Guide\n=====\n\nbody\n"), Some("Guide".to_string()));
        assert!(extract_sections_pub("---\ntitle: x\n---\n\nno headings\n").is_empty());
    }

    #[test]
    fn extract_rationale_matches_markers_at_word_boundary() {
        let content = "\
// TODO: fix the retry path
# NOTE: this is a design decision
<!-- HACK: workaround for #123 -->
plain prose mentioning todo and notes lowercase
let NOTE_CONST = 1; // a const, not a marker
This is IMPORTANT: keep it.
";
        let r = extract_rationale_pub(content);
        let markers: Vec<&str> = r.iter().map(|x| x.marker.as_str()).collect();
        // TODO, NOTE, HACK, IMPORTANT — the lowercase prose line and NOTE_CONST
        // (word-boundary + case guard) must NOT match.
        assert_eq!(
            markers,
            vec!["TODO", "NOTE", "HACK", "IMPORTANT"],
            "only uppercase word-boundary markers match, got {:?}",
            markers
        );
        assert_eq!(r[0].text, "TODO: fix the retry path");
        assert_eq!(r[0].line, 1);
        assert_eq!(r[2].text, "HACK: workaround for #123", "trailing --> is trimmed");
    }

    #[test]
    fn classify_docs() {
        let fm = DocFrontmatter::default();
        assert_eq!(classify_doc("docs/requirements/auth.md", &fm).doc_type, "requirement");
        assert_eq!(classify_doc("docs/design/api.md", &fm).doc_type, "design");
        assert_eq!(classify_doc("README.md", &fm).doc_type, "usage");
        assert_eq!(classify_doc("CHANGELOG.md", &fm).doc_type, "changelog");
        assert_eq!(classify_doc("docs/guide/setup.md", &fm).doc_type, "usage");
        assert_eq!(classify_doc("docs/misc/notes.md", &fm).doc_type, "doc");
    }

    #[test]
    fn classify_marketplace_as_extension() {
        let fm = DocFrontmatter::default();
        let c = classify_doc("marketplace/skills/test-gen/SKILL.md", &fm);
        assert!(matches!(c.kind, NodeKind::Extension));
        assert_eq!(c.doc_type, "extension");
        assert_eq!(c.doc_category, Some("skill".into()));

        let c2 = classify_doc("marketplace/commands/commit.md", &fm);
        assert!(matches!(c2.kind, NodeKind::Extension));
        assert_eq!(c2.doc_category, Some("command".into()));
    }

    #[test]
    fn classify_features_and_plans() {
        let fm = DocFrontmatter::default();
        assert_eq!(classify_doc("docs/features/01-codebase.md", &fm).doc_type, "feature");
        assert_eq!(classify_doc("docs/superpowers/plans/2026-plan.md", &fm).doc_type, "design");
        assert_eq!(classify_doc("docs/roadmap/gaps.md", &fm).doc_type, "design");
    }

    /// #392: each framework's spec folder classifies as `openspec/specs/` does.
    #[test]
    fn framework_spec_folders_classify_like_openspec() {
        let fm = DocFrontmatter::default();
        for (path, want) in [
            ("openspec/specs/auth/spec.md", "feature"),
            ("specs/001-auth/spec.md", "feature"),
            ("specs/002a-gaps/tasks.md", "feature"),
            (".kiro/specs/auth/tasks.md", "feature"),
            ("openspec/specs/auth/design.md", "design"),
            ("specs/001-auth/design.md", "design"),
            (".kiro/specs/auth/design.md", "design"),
            (".kiro/specs/auth/requirements.md", "requirement"),
            ("openspec/product/vision.md", "requirement"),
        ] {
            assert_eq!(classify_doc(path, &fm).doc_type, want, "{path}");
        }
        assert_ne!(classify_doc("specs/auth/notes.md", &fm).doc_type, "feature");
    }

    #[test]
    fn frontmatter_overrides_path() {
        let fm = DocFrontmatter { doc_type: Some("requirement".into()), ..Default::default() };
        let c = classify_doc("random/path/file.md", &fm);
        assert_eq!(c.doc_type, "requirement");
    }

    #[test]
    fn frontmatter_skill_type() {
        let fm = DocFrontmatter {
            doc_type: Some("skill".into()),
            name: Some("my-skill".into()),
            ..Default::default()
        };
        let c = classify_doc("marketplace/skills/x/SKILL.md", &fm);
        assert!(matches!(c.kind, NodeKind::Extension));
        assert_eq!(c.doc_type, "skill");
    }

    #[test]
    fn parse_frontmatter_basic() {
        let content = "---\ntype: design\ncategory: api\ntitle: API Design\n---\n# Content";
        let fm = parse_frontmatter(content);
        assert_eq!(fm.doc_type, Some("design".into()));
        assert_eq!(fm.category, Some("api".into()));
        assert_eq!(fm.title, Some("API Design".into()));
    }

    #[test]
    fn parse_frontmatter_missing() {
        let fm = parse_frontmatter("# No frontmatter\nJust content.");
        assert!(fm.doc_type.is_none());
    }

    #[test]
    fn parse_frontmatter_skill() {
        let content = "---\nname: test-gen\ndescription: Generate tests\n---\n# Skill";
        let fm = parse_frontmatter(content);
        assert_eq!(fm.name, Some("test-gen".into()));
        assert_eq!(fm._description, Some("Generate tests".into()));
    }

    #[test]
    fn extract_fn_mentions_from_backticks() {
        let content =
            "Use `greet` to say hello. The `validate` function checks input. Ignore `src/foo.ts`.";
        let names = extract_fn_mentions(content);
        assert!(names.contains(&"greet".to_string()));
        assert!(names.contains(&"validate".to_string()));
        assert!(!names.iter().any(|n| n.contains("src")));
    }

    /// DEFECT 1: `extract_file_refs` iterated EVERY `split('`')` segment, so it
    /// scanned prose OUTSIDE backticks — while its sibling `extract_fn_mentions`
    /// correctly filters `i % 2 == 1`. The old test could not catch this: its
    /// only slash-bearing segment happened to be the backticked one.
    ///
    /// Breaking mutation: drop the `i % 2 == 1` guard — the prose path below is
    /// extracted even though nothing in the doc marks it as code.
    #[test]
    fn file_refs_come_only_from_inside_backticks() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/real.py"), "pass").unwrap();
        std::fs::write(dir.path().join("src/prose.py"), "pass").unwrap();
        let root = dir.path().to_string_lossy().to_string();

        // Both paths exist on disk. `src/real.py` is backticked; src/prose.py sits
        // in an EVEN (outside-backticks) segment as its own whitespace-delimited
        // token — so it survives the existing no-space rule and only the parity
        // filter can reject it. That is exactly the case the old test missed,
        // because its prose segment still held spaces after `trim()`.
        let content = "See `src/real.py` and `x` src/prose.py `y` done.";
        let refs = extract_file_refs(content, &root);
        assert_eq!(refs.len(), 1, "only the backticked path is a reference: {refs:?}");
        assert_eq!(
            refs[0], "src/real.py",
            "REPO-RELATIVE, not the joined absolute path — a machine-absolute target can \
             never match a node's file_path (98.9% of which are repo-relative), which is \
             why doc references could not resolve at all"
        );
    }

    /// DEFECT 2: `Path::join` REPLACES the whole path when its argument is
    /// absolute, so `repo.join("/")` is `/` — which exists, and got inserted.
    /// Live consequence: 2,038 edges targeting literally `/`, plus 53,018
    /// targeting absolute paths, including machine-specific ones like
    /// `/abs/path/to/some-repo/src/` that leak a local filesystem
    /// layout into the graph and can never be repo-relative.
    ///
    /// Breaking mutation: remove the `starts_with('/')` rejection — `/` and the
    /// absolute path are both extracted again.
    #[test]
    fn an_absolute_specifier_is_not_a_repo_reference() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/ok.py"), "pass").unwrap();
        let root = dir.path().to_string_lossy().to_string();

        // `/` exists on every machine; the absolute path exists too (it IS the
        // tempdir). Neither is a reference to something in this repo.
        let content = format!("Root `/` and `{root}/src/ok.py` and `src/ok.py`.");
        let refs = extract_file_refs(&content, &root);
        assert_eq!(refs.len(), 1, "only the repo-relative path counts: {refs:?}");
        assert!(refs[0].ends_with("src/ok.py"));
        assert!(!refs.iter().any(|r| r == "/"), "`/` is never a doc reference");
    }

    /// DEFECT 3: `extract_fn_mentions` accepted any all-alphanumeric token, so a
    /// bare number became a "function mention" — live, 4,342 edges target things
    /// like `429`. No identifier in any indexed language starts with a digit, so
    /// this is a language rule rather than a denylist.
    ///
    /// Breaking mutation: remove the leading-digit rejection.
    #[test]
    fn a_numeric_literal_is_not_a_function_mention() {
        let names = extract_fn_mentions("Returns `429` on rate limit, handled by `retryAfter`.");
        assert!(names.contains(&"retryAfter".to_string()), "a real identifier still counts");
        assert!(
            !names.iter().any(|n| n == "429"),
            "a bare number cannot name a function: {names:?}"
        );
        // Identifiers that merely CONTAIN digits are still fine.
        let names = extract_fn_mentions("Call `parseV2` and `h264Decode`.");
        assert!(names.contains(&"parseV2".to_string()));
        assert!(names.contains(&"h264Decode".to_string()));
    }

    #[test]
    fn extract_file_refs_from_content() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.py"), "pass").unwrap();

        let content = "See `src/main.py` for the entry point.";
        let refs = extract_file_refs(content, &dir.path().to_string_lossy());
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0], "src/main.py", "repo-relative");
    }

    /// #246: markdown links resolve like backticked paths — including source
    /// files, anchors stripped, `../` against the doc's own dir.
    #[test]
    fn markdown_links_resolve_against_the_docs_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("shop")).unwrap();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("shop/cart.ts"), "x").unwrap();
        std::fs::write(dir.path().join("shop/README.md"), "x").unwrap();
        std::fs::write(dir.path().join("docs/guide.md"), "x").unwrap();
        let root = dir.path().to_string_lossy().to_string();

        let links = extract_doc_links(
            "See [the cart](../shop/cart.ts#Cart) for it.",
            "docs/guide.md",
            &root,
        );
        assert_eq!(links.internal, ["shop/cart.ts".to_string()]);
        assert!(links.external.is_empty());
        // A doc beside its target resolves doc-relative.
        let links = extract_doc_links("See [the cart](cart.ts).", "shop/README.md", &root);
        assert_eq!(links.internal, ["shop/cart.ts".to_string()]);
    }

    /// #246: rst and asciidoc link targets resolve; externals are named.
    #[test]
    fn rst_and_adoc_targets_resolve_and_externals_stay_named() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.py"), "pass").unwrap();
        let root = dir.path().to_string_lossy().to_string();

        let links = extract_doc_links("See `the code <src/a.py>`_ here.", "guide.rst", &root);
        assert_eq!(links.internal, ["src/a.py".to_string()]);
        let links = extract_doc_links("See link:src/a.py[the code].", "guide.adoc", &root);
        assert_eq!(links.internal, ["src/a.py".to_string()]);
        let links = extract_doc_links("See xref:src/a.py[].", "guide.adoc", &root);
        assert_eq!(links.internal, ["src/a.py".to_string()]);
        // Double-backtick rst literals count as backticked paths.
        let links = extract_doc_links("See ``src/a.py`` here.", "guide.rst", &root);
        assert_eq!(links.internal, ["src/a.py".to_string()]);
        // Externals are named, never resolved or dropped.
        let links = extract_doc_links("See [x](https://example.com/y).", "g.md", &root);
        assert!(links.internal.is_empty());
        assert_eq!(links.external, ["https://example.com/y".to_string()]);
    }

    /// #246: absolute paths, root escapes, and broken links resolve to
    /// nothing — and a repo-root hit keeps its meaning over a doc-dir one.
    #[test]
    fn link_resolution_rejects_escapes_and_prefers_repo_root() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("docs/shop")).unwrap();
        std::fs::create_dir_all(dir.path().join("shop")).unwrap();
        std::fs::write(dir.path().join("docs/shop/cart.ts"), "decoy").unwrap();
        std::fs::write(dir.path().join("shop/cart.ts"), "real").unwrap();
        let root = dir.path().to_string_lossy().to_string();

        let links = extract_doc_links("See [c](shop/cart.ts).", "docs/guide.md", &root);
        assert_eq!(
            links.internal,
            ["shop/cart.ts".to_string()],
            "repo-root wins, the doc-local decoy loses"
        );
        let links = extract_doc_links("See [c](../../etc/passwd).", "docs/guide.md", &root);
        assert!(links.internal.is_empty() && links.external.is_empty(), "escapes are dropped");
        let links = extract_doc_links("See [c](/abs/path).", "docs/guide.md", &root);
        assert!(links.internal.is_empty() && links.external.is_empty(), "absolute is dropped");
        let links = extract_doc_links("See [c](nope/missing.ts).", "docs/guide.md", &root);
        assert!(links.internal.is_empty() && links.external.is_empty(), "broken links stay silent");
    }

    // index_docs and marketplace tests moved to tasks/processors/doc.rs and tests.rs

    // ── IR Doc Parser Tests ──────────────────────────────────────────

    #[test]
    fn parse_to_ir_with_full_frontmatter() {
        let content = "---\nname: Workflow System\ndescription: A phased workflow\ndate: 2026-04-17\nstatus: complete\norigin: conversation\n---\n\n# Workflow System\n\n## Problem\n\nAI starts cold.\n\n## Solution\n\nUse phases.\n";
        let doc = parse_to_ir(content, "docs/ideas/01-workflow.md", "/tmp/repo");

        assert_eq!(doc.base.name, "Workflow System");
        assert_eq!(doc.doc_type, Some("idea".into()));
        assert_eq!(doc.base.category, Some("idea".into()));
        assert_eq!(doc.status, Some("complete".into()));
        assert_eq!(doc.origin, Some("conversation".into()));
        assert_eq!(doc.date, Some("2026-04-17".into()));
        assert_eq!(doc.description, Some("A phased workflow".into()));
        assert_eq!(doc.title, Some("Workflow System".into()));
        assert_eq!(doc.frontmatter["name"], "Workflow System");
    }

    #[test]
    fn parse_to_ir_without_frontmatter() {
        let content = "# Plain Readme\n\nSome content here.\n\n## Section One\n\nDetails.\n";
        let doc = parse_to_ir(content, "README.md", "/tmp/repo");

        assert_eq!(doc.title, Some("Plain Readme".into()));
        assert!(doc.frontmatter.is_empty());
        assert!(doc.status.is_none());
        assert!(doc.origin.is_none());
        assert_eq!(doc.doc_type, Some("usage".into())); // README → usage
    }

    #[test]
    fn parse_to_ir_extracts_sections() {
        let content = "# Title\n\nIntro.\n\n## Problem\n\nAI is forgetful.\n\n## Solution\n\nUse documents.\n\n### Sub-section\n\nDetails.\n";
        let doc = parse_to_ir(content, "doc.md", "/tmp/repo");

        assert!(doc.sections.len() >= 3); // Title, Problem, Solution (maybe Sub-section)
        let problem = doc.sections.iter().find(|s| s.heading == "Problem").unwrap();
        assert_eq!(problem.level, 2);
        assert!(problem.content_preview.as_ref().unwrap().contains("forgetful"));
    }

    #[test]
    fn parse_to_ir_extracts_code_blocks() {
        let content = "# Doc\n\n```rust\nfn main() {}\n```\n\n```yaml\nkey: value\n```\n";
        let doc = parse_to_ir(content, "doc.md", "/tmp/repo");

        assert_eq!(doc.code_blocks.len(), 2);
        assert_eq!(doc.code_blocks[0].language, Some("rust".into()));
        assert!(doc.code_blocks[0].content.contains("fn main"));
        assert_eq!(doc.code_blocks[1].language, Some("yaml".into()));
    }

    #[test]
    fn parse_to_ir_extracts_symbol_references() {
        let content = "Use `parse_file` and `get_callers` for analysis. See `src/main.rs`.";
        let doc = parse_to_ir(content, "doc.md", "/tmp/repo");

        assert!(doc.symbol_references.contains(&"parse_file".to_string()));
        assert!(doc.symbol_references.contains(&"get_callers".to_string()));
        // src/main.rs should NOT be in symbol references (has / and .)
        assert!(!doc.symbol_references.iter().any(|s| s.contains("src")));
    }

    #[test]
    fn parse_to_ir_extracts_doc_refs() {
        let content = "See [ideas](./ideas/01-workflow.md) and [blueprint](../blueprints/01.md).";
        let doc = parse_to_ir(content, "doc.md", "/tmp/repo");

        assert!(doc.doc_references.iter().any(|r| r.contains("01-workflow.md")));
        assert!(doc.doc_references.iter().any(|r| r.contains("01.md")));
    }

    #[test]
    fn parse_to_ir_infers_doc_type_from_path() {
        let content = "# Some Design\n\nContent.";
        let doc = parse_to_ir(content, "docs/design/01-daemon/architecture.md", "/tmp/repo");
        assert_eq!(doc.doc_type, Some("design".into()));
        assert_eq!(doc.base.category, Some("design".into()));
    }

    #[test]
    fn parse_to_ir_base_fields() {
        let content = "---\nname: Test\n---\n# Test\nline 2\nline 3\n";
        let doc = parse_to_ir(content, "docs/test.md", "/tmp/repo");

        assert_eq!(doc.base.file, "docs/test.md");
        assert_eq!(doc.base.extension, Some(".md".into()));
        assert_eq!(doc.base.language, Some("markdown".into()));
        assert_eq!(doc.base.node_type, Some("doc".into()));
        assert!(doc.base.tags.contains(&"doc".to_string()));
    }
}
