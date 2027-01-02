/// Fetch library content from URL (async part).
pub async fn fetch_lib_url(url: &str) -> Result<String, String> {
    fetch_url(url).await
}

/// Index pre-fetched library content (sync part — safe to hold mutex).
/// Legacy single-URL path; superseded by [`resolve_library_pages`] for the
/// multi-source component-derivation flow, retained for the direct-URL API.
#[allow(dead_code)]
pub fn index_lib_content(
    lib_name: &str,
    url: &str,
    content: &str,
    version: Option<&str>,
) -> Result<LibIndexResult, String> {
    let source_type = detect_source_type(url, content);

    let docs = match source_type.as_str() {
        "llms.txt" => parse_llms_txt(content, lib_name),
        "markdown" => parse_markdown(content, lib_name, url),
        _ => parse_markdown(content, lib_name, url),
    };

    let indexed = docs.len() as u32;

    Ok(LibIndexResult {
        lib_name: lib_name.to_string(),
        docs_indexed: indexed,
        source_type,
        version: version.map(|v| v.to_string()),
    })
}

/// Fetch and store dependency versions from a project's manifest files.
///
/// Dispatches through the `ManifestAdapter` registry: any registered ecosystem
/// (`npm`, `cargo`, `pypi`, `go`) contributes its dep entries. New ecosystems
/// only require a new adapter — this function never grows another branch.
pub fn extract_dep_versions(_repo_id: &str, repo_path: &str) -> Result<Vec<DepVersion>, String> {
    let repo = std::path::Path::new(repo_path);
    let mut deps = Vec::new();

    for filename in ["package.json", "Cargo.toml", "pyproject.toml", "go.mod"] {
        let Ok(content) = std::fs::read_to_string(repo.join(filename)) else {
            continue;
        };
        let Some(adapter) = crate::adapters::manifest::manifest_adapter_for_filename(filename)
        else {
            continue;
        };
        deps.extend(adapter.parse_dependencies(&content));
    }

    Ok(deps)
}

/// Detect the local-dep marker in an npm version string.
///
/// Returns the payload after the protocol prefix for:
///   - `link:../foo` → `Some("../foo")` — local sibling folder
///   - `file:./local-tgz.tgz` → `Some("./local-tgz.tgz")` — local tarball
///   - `workspace:*` / `workspace:^1.2.3` → `Some("*")` / `Some("^1.2.3")` — resolved by dep NAME within the workspace
///
/// Git / http / npm-registry versions return `None`.
pub fn npm_local_source(version: &str) -> Option<String> {
    for prefix in ["link:", "workspace:", "file:"] {
        if let Some(rest) = version.strip_prefix(prefix) {
            return Some(rest.to_string());
        }
    }
    None
}

/// Detect the local-dep marker in a Cargo dependency table.
///
/// Cargo local deps use `{ path = "../sibling" }`. The `path` key alone is
/// enough — `version` may be present alongside `path` (for publishing a
/// hybrid dep) but the resolution still goes local first, so we treat it as
/// local for the folder→workspace rollup.
///
/// Returns `Some(path_string)` when a `path` key is present, `None` otherwise.
pub fn cargo_local_source(dep_value: &toml::Value) -> Option<String> {
    dep_value.as_table().and_then(|t| t.get("path")).and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// Parse npm dependency sections from a `package.json` value.
///
/// Emits one `DepVersion` per (name, section) pair across `dependencies`,
/// `devDependencies`, and `peerDependencies`. Local-protocol versions
/// (`link:`, `workspace:`, `file:`) are tagged via `local_source` so the
/// caller can route them to `folder_dependencies` instead of writing them
/// as external libraries.
pub fn parse_npm_deps(pkg: &serde_json::Value) -> Vec<DepVersion> {
    let mut out = Vec::new();
    for section in &["dependencies", "devDependencies", "peerDependencies"] {
        let Some(obj) = pkg.get(section).and_then(|v| v.as_object()) else { continue };
        for (name, ver) in obj {
            let version = ver.as_str().unwrap_or("*").to_string();
            let local_source = npm_local_source(&version);
            out.push(DepVersion {
                lib_name: name.clone(),
                version: clean_version(&version),
                raw_version: version,
                source: "package.json".into(),
                dev: *section != "dependencies",
                local_source,
            });
        }
    }
    out
}

/// Parse Cargo dependency sections from a `Cargo.toml` value.
///
/// Emits one `DepVersion` per (name, section) pair across `dependencies`,
/// `dev-dependencies`, and `build-dependencies`. Deps declared with `path = "..."`
/// are tagged via `local_source` for local rollup.
pub fn parse_cargo_deps(cargo: &toml::Value) -> Vec<DepVersion> {
    let mut out = Vec::new();
    for section in &["dependencies", "dev-dependencies", "build-dependencies"] {
        let Some(obj) = cargo.get(section).and_then(|v| v.as_table()) else { continue };
        for (name, ver) in obj {
            let version = match ver {
                toml::Value::String(s) => s.clone(),
                toml::Value::Table(t) => {
                    t.get("version").and_then(|v| v.as_str()).unwrap_or("*").to_string()
                }
                _ => "*".into(),
            };
            let local_source = cargo_local_source(ver);
            out.push(DepVersion {
                lib_name: name.clone(),
                version: clean_version(&version),
                raw_version: version,
                source: "Cargo.toml".into(),
                dev: *section != "dependencies",
                local_source,
            });
        }
    }
    out
}

/// Parse `[project.dependencies]` from a `pyproject.toml` value.
///
/// PEP 621 only. `[tool.poetry.dependencies]` and `[tool.uv.sources]` local
/// deps are on the 1b/1c roadmap.
pub fn parse_pyproject_deps(pyp: &toml::Value) -> Vec<DepVersion> {
    let mut out = Vec::new();
    let Some(deps_arr) =
        pyp.get("project").and_then(|v| v.get("dependencies")).and_then(|v| v.as_array())
    else {
        return out;
    };
    for dep in deps_arr {
        if let Some(s) = dep.as_str() {
            let (name, ver) = parse_pep508(s);
            out.push(DepVersion {
                lib_name: name,
                version: ver.clone(),
                raw_version: ver,
                source: "pyproject.toml".into(),
                dev: false,
                local_source: None,
            });
        }
    }
    out
}

#[allow(dead_code)] // legacy single-URL index result; see index_lib_content
#[derive(Debug, Clone, serde::Serialize)]
pub struct LibIndexResult {
    pub lib_name: String,
    pub docs_indexed: u32,
    pub source_type: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DepVersion {
    pub lib_name: String,
    pub version: String,
    pub raw_version: String,
    pub source: String,
    pub dev: bool,
    /// When the dep resolves to a local sibling (npm `link:`, `workspace:`,
    /// `file:`; Cargo `path=`), the payload after the protocol prefix (or the
    /// path string for Cargo). `None` for registry / git / http deps. The
    /// writer routes `Some(_)` deps to `folder_dependencies` and skips the
    /// external-library upsert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_source: Option<String>,
}

#[allow(dead_code)] // planned: full lib doc API response type
#[derive(Debug, Clone, serde::Serialize)]
pub struct LibDoc {
    pub id: String,
    pub title: String,
    pub url: String,
    pub summary: String,
    pub content: Option<String>,
    pub source_type: String,
    pub component: String,
    pub indexed_at: String,
}

pub struct ParsedDoc {
    pub title: String,
    pub summary: String,
    pub content: String,
    pub component: Option<String>,
}

/// Whether a response is an HTML page rather than the text document we asked
/// for.
///
/// A `.txt` URL that answers with HTML is a HOST SAYING NO in a way that looks
/// like yes — the SPA catch-all. It is not documentation, and accepting it is
/// how an unrelated application's homepage got stored as a library's
/// documentation: 200, 1,206 bytes, every layer reported success, and the test
/// asserting "at least one page" passed.
///
/// Permissive except for HTML. A static host may send `text/plain`,
/// `application/octet-stream`, or no content-type at all, and none of those are
/// grounds to reject. The body is sniffed too, because a host that mislabels
/// HTML as `text/plain` is still serving HTML.
pub fn looks_like_html(content_type: Option<&str>, body: &str) -> bool {
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html")) {
        return true;
    }
    // CHARS, not bytes. Slicing at byte 200 panics when that offset lands
    // inside a multi-byte character — rokkit's index has an em-dash there.
    let head: String = body.trim_start().chars().take(200).collect::<String>().to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html")
}

// ── Library URLs reach only the public internet (CodeQL #1, SSRF) ──────────
//
// A library's docs URL comes from the API and the MCP `add_library` tool, so an
// agent could aim the daemon at `http://169.254.169.254/` or a service on
// localhost and read the answer back as "docs". Every hop — the first request
// and each redirect — is http(s) to a host whose every address is public, and
// the connection is pinned to the address that was checked, so a second DNS
// answer cannot swap it.

use sensei_model::net::addr::is_public_ip;

/// The URL and the checked address to connect to, or why it is refused.
async fn public_target(url: &str) -> Result<(reqwest::Url, std::net::SocketAddr), String> {
    let url = reqwest::Url::parse(url).map_err(|e| format!("{url}: not a URL ({e})"))?;
    checked(url).await
}

/// A redirect's `Location`, resolved against the URL it came from, checked like the first hop.
async fn redirect_target(
    base: &reqwest::Url,
    location: &str,
) -> Result<(reqwest::Url, std::net::SocketAddr), String> {
    let url =
        base.join(location).map_err(|e| format!("redirect to {location}: not a URL ({e})"))?;
    checked(url).await
}

async fn checked(url: reqwest::Url) -> Result<(reqwest::Url, std::net::SocketAddr), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{url}: only http(s) library URLs are fetched"));
    }
    let host = url.host_str().ok_or_else(|| format!("{url}: no host"))?.to_string();
    let port = url.port_or_known_default().ok_or_else(|| format!("{url}: no port"))?;
    let addrs: Vec<std::net::SocketAddr> =
        tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
            .await
            .map_err(|e| format!("{url}: cannot resolve {host} ({e})"))?
            .collect();
    match addrs.iter().find(|a| !is_public_ip(a.ip())) {
        Some(bad) => {
            Err(format!("{url}: {host} resolves to {}, which is not a public address", bad.ip()))
        }
        None => {
            addrs.first().copied().map(|a| (url, a)).ok_or_else(|| format!("{host}: no address"))
        }
    }
}

/// GET a library URL: every hop checked, redirects followed by hand (at most 5).
async fn guarded_get(url: &str, timeout_secs: u64) -> Result<reqwest::Response, String> {
    let (mut target, mut addr) = public_target(url).await?;
    for _ in 0..=5 {
        let host = target.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .redirect(reqwest::redirect::Policy::none())
            .resolve(&host, addr)
            .build()
            .map_err(|e| format!("HTTP client error: {}", e))?;
        let resp =
            client.get(target.clone()).send().await.map_err(|e| format!("Fetch failed: {}", e))?;
        if !resp.status().is_redirection() {
            return Ok(resp);
        }
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| format!("{target}: redirect without a Location"))?
            .to_string();
        (target, addr) = redirect_target(&target, &location).await?;
    }
    Err(format!("{url}: more than 5 redirects"))
}

/// Fetch a URL. Public so MCP handler can use it.
pub async fn fetch_lib_url_with_timeout(url: &str, timeout_secs: u64) -> Result<String, String> {
    let resp = guarded_get(url, timeout_secs).await?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = resp.text().await.map_err(|e| format!("Read body: {}", e))?;
    // A 200 is not agreement about WHAT was returned.
    if looks_like_html(content_type.as_deref(), &body) {
        return Err(format!(
            "{url} returned an HTML page, not a text document — the host answers 200 for \
             unknown paths, so this is a miss dressed as a hit"
        ));
    }
    Ok(body)
}

async fn fetch_url(url: &str) -> Result<String, String> {
    let resp = guarded_get(url, 15).await?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.text().await.map_err(|e| format!("Read body: {}", e))
}

/// Legacy source-type sniffer for the single-URL path. The multi-source flow
/// uses [`detect_lib_source`] + explicit enum labels; kept for the direct-URL
/// helpers ([`index_lib_content`], [`parse_docs`]).
#[allow(dead_code)]
pub fn detect_source_type(url: &str, content: &str) -> String {
    if url.ends_with("llms.txt") || url.ends_with("llms-full.txt") {
        return "llms.txt".into();
    }
    if url.contains("raw.githubusercontent.com") || url.ends_with(".md") {
        return "markdown".into();
    }
    if content.starts_with("# ") || content.contains("\n## ") {
        return "markdown".into();
    }
    "text".into()
}

/// Parse content into documentation sections, auto-detecting format. Legacy
/// heading-splitter for a single fetched URL; the component-derivation flow
/// uses [`docs_from_source_files`] / [`parse_single_file`] instead.
#[allow(dead_code)]
pub fn parse_docs(content: &str, lib_name: &str, url: &str) -> Vec<ParsedDoc> {
    let source_type = detect_source_type(url, content);
    match source_type.as_str() {
        "llms.txt" => parse_llms_txt(content, lib_name),
        _ => parse_markdown(content, lib_name, url),
    }
}

/// Parse llms.txt format — sections delimited by `# heading` with content.
#[allow(dead_code)] // legacy heading-splitter; used by index_lib_content/parse_docs + tests
fn parse_llms_txt(content: &str, lib_name: &str) -> Vec<ParsedDoc> {
    let mut docs = Vec::new();
    let mut current_title = String::new();
    let mut current_content = String::new();

    for line in content.lines() {
        if let Some(title) = line.strip_prefix("# ") {
            // Flush previous section
            if !current_title.is_empty() && !current_content.trim().is_empty() {
                let summary = current_content.lines().take(3).collect::<Vec<_>>().join(" ");
                docs.push(ParsedDoc {
                    title: current_title.clone(),
                    summary: summary.chars().take(200).collect(),
                    content: current_content.trim().to_string(),
                    component: None,
                });
            }
            current_title = title.trim().to_string();
            current_content.clear();
        } else if let Some(title) = line.strip_prefix("## ") {
            // Sub-section becomes component
            if !current_title.is_empty() && !current_content.trim().is_empty() {
                let summary = current_content.lines().take(3).collect::<Vec<_>>().join(" ");
                docs.push(ParsedDoc {
                    title: current_title.clone(),
                    summary: summary.chars().take(200).collect(),
                    content: current_content.trim().to_string(),
                    component: None,
                });
            }
            current_title = title.trim().to_string();
            current_content.clear();
        } else {
            current_content.push_str(line);
            current_content.push('\n');
        }
    }

    // Flush last section
    if !current_title.is_empty() && !current_content.trim().is_empty() {
        let summary = current_content.lines().take(3).collect::<Vec<_>>().join(" ");
        docs.push(ParsedDoc {
            title: current_title,
            summary: summary.chars().take(200).collect(),
            content: current_content.trim().to_string(),
            component: None,
        });
    }

    if docs.is_empty() {
        // Treat entire content as one doc
        let summary = content.lines().take(3).collect::<Vec<_>>().join(" ");
        docs.push(ParsedDoc {
            title: lib_name.to_string(),
            summary: summary.chars().take(200).collect(),
            content: content.to_string(),
            component: None,
        });
    }

    docs
}

#[allow(dead_code)] // legacy markdown splitter; used by index_lib_content/parse_docs
fn parse_markdown(content: &str, lib_name: &str, _url: &str) -> Vec<ParsedDoc> {
    // Same as llms_txt for now — split by headings
    parse_llms_txt(content, lib_name)
}

// ── Component-derivation & multi-source llms ingestion ──────────────────────
//
// Populates `library_content` (kind `page`) with PER-COMPONENT pages so `get_lib_docs(name,
// component)` resolves to the right page. Two layouts are supported:
//   1. per-file `components/<name>.txt` + top-level `.txt` (e.g. rokkit)
//   2. single-file `llms-full.txt` with `##`/`### <lib> <cmd>` sections (dbd)
// …across three sources: local dir, website llms URL, GitHub tree URL.

/// Where a library's llms docs come from. Detected from the trigger `url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibSource {
    /// A local directory on disk (may be the llms root or a repo root).
    LocalDir(String),
    /// A `github.com/owner/repo/tree/branch/path` docs directory.
    GitHubTree { owner: String, repo: String, branch: String, path: String },
    /// A website llms URL (index or single-file), e.g. `https://x/llms/index.txt`.
    Website(String),
}

/// A single fetched source file (its stem/name + raw content). `stem` is the
/// filename without extension (kebab), used to derive the component when a page
/// maps 1:1 to a file (per-file layout).
pub struct SourceFile {
    /// Filename stem, kebab (e.g. `list`, `cli`, `index`, `llms-full`).
    pub stem: String,
    /// Raw file content.
    pub content: String,
    /// Origin URL or local path for the page's `url`/`local_path` column.
    pub location: String,
    /// True when this file lives under a `components/` directory.
    pub is_component_file: bool,
}

/// Slugify a heading into a component id: lowercase, spaces/punct → `-`,
/// collapse repeats, trim leading/trailing `-`.
pub fn slug(heading: &str) -> String {
    let mut out = String::with_capacity(heading.len());
    let mut prev_dash = false;
    for ch in heading.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Derive a component id from a section heading, stripping a leading
/// library-name token so `### dbd deploy` → `deploy`, `## Commands` →
/// `commands`, `### Global options` → `global-options`. When the heading is a
/// single token equal to the lib name, keeps it (avoids an empty component).
pub fn component_from_heading(heading: &str, lib_name: &str) -> String {
    let full = slug(heading);
    let lib = slug(lib_name);
    if lib.is_empty() {
        return full;
    }
    // Strip a leading `<lib>-` prefix (the "dbd" in "### dbd deploy").
    if let Some(rest) = full.strip_prefix(&format!("{lib}-"))
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    full
}

/// Component id for a per-file page from its filename stem. `index`, `llms`,
/// `llms-full` map to the overview (returns `None`); anything else → the stem.
pub fn component_from_stem(stem: &str) -> Option<String> {
    let s = slug(stem);
    match s.as_str() {
        "" | "index" | "llms" | "llms-full" => None,
        _ => Some(s),
    }
}

/// Build a `ParsedDoc` with a 200-char summary from the first lines of content.
fn make_doc(title: String, content: String, component: Option<String>) -> ParsedDoc {
    let summary: String = content.lines().take(3).collect::<Vec<_>>().join(" ");
    ParsedDoc {
        title,
        summary: summary.chars().take(200).collect(),
        content: content.trim().to_string(),
        component,
    }
}

/// Split a single-file llms doc (`llms-full.txt`) into per-section pages.
///
/// The `#` title + any preamble before the first `##`/`###` heading becomes the
/// overview page (`component = None`). Every `##` and `###` heading starts a new
/// page whose `component` is derived via [`component_from_heading`]. Deeper
/// headings (`####`+) stay inside the current section's body.
pub fn parse_single_file(content: &str, lib_name: &str) -> Vec<ParsedDoc> {
    let mut docs = Vec::new();
    let mut overview_title = lib_name.to_string();
    let mut preamble = String::new();
    let mut cur_heading: Option<String> = None;
    let mut cur_body = String::new();
    let mut seen_section = false;

    // Emit a page per heading even when its body is empty: a `## Commands`
    // section whose body is just deeper sub-sections is still a real page
    // (e.g. dbd's `## Commands` → `### dbd deploy`). Only a blank heading is
    // skipped.
    let flush = |docs: &mut Vec<ParsedDoc>, heading: &str, body: &str| {
        if heading.trim().is_empty() {
            return;
        }
        let component = component_from_heading(heading, lib_name);
        let component = if component.is_empty() { None } else { Some(component) };
        // Fall back to the heading as content when the section body is empty so
        // the page is never stored with empty content.
        let content =
            if body.trim().is_empty() { heading.trim().to_string() } else { body.to_string() };
        docs.push(make_doc(heading.trim().to_string(), content, component));
    };

    // Inside a fenced block NOTHING is markdown. This is a line scan, not a
    // parser, so without the guard a `#` shell comment reads as a title and is
    // dropped, and a `## ` in a fenced markdown sample starts a page.
    //
    // MEASURED on dbd's llms-full.txt: 7 such lines. Three code examples lost
    // the comments labelling them and four lines documenting --no-cache /
    // --clear-cache disappeared — while the page still looked complete, which
    // is what made it worth fixing rather than noting (R4).
    let mut in_fence = false;

    for line in content.lines() {
        // ``` or ~~~, allowing the leading indentation a nested list gives.
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_fence = !in_fence;
            if cur_heading.is_some() {
                cur_body.push_str(line);
                cur_body.push('\n');
            } else {
                preamble.push_str(line);
                preamble.push('\n');
            }
            continue;
        }
        if in_fence {
            // Verbatim, whatever it looks like.
            if cur_heading.is_some() {
                cur_body.push_str(line);
                cur_body.push('\n');
            } else {
                preamble.push_str(line);
                preamble.push('\n');
            }
            continue;
        }

        // Section boundary: `## ` or `### ` (but not `#### `+).
        let is_section = (line.starts_with("## ") && !line.starts_with("### "))
            || (line.starts_with("### ") && !line.starts_with("#### "));

        if let Some(title) = line.strip_prefix("# ").filter(|_| !line.starts_with("## ")) {
            // Top-level title for the overview.
            if !seen_section {
                overview_title = title.trim().to_string();
            }
            continue;
        }

        if is_section {
            if let Some(h) = cur_heading.take() {
                flush(&mut docs, &h, &cur_body);
            }
            let heading = line.trim_start_matches('#').trim().to_string();
            cur_heading = Some(heading);
            cur_body.clear();
            seen_section = true;
        } else if cur_heading.is_some() {
            cur_body.push_str(line);
            cur_body.push('\n');
        } else {
            preamble.push_str(line);
            preamble.push('\n');
        }
    }
    if let Some(h) = cur_heading.take() {
        flush(&mut docs, &h, &cur_body);
    }

    // Overview page from the title + preamble.
    if !preamble.trim().is_empty() {
        docs.insert(0, make_doc(overview_title, preamble, None));
    } else if docs.is_empty() {
        docs.push(make_doc(lib_name.to_string(), content.to_string(), None));
    }
    docs
}

/// Turn a set of fetched source files into per-component pages. Prefers the
/// per-file `components/` layout; if the only meaningful file is a single
/// `llms-full.txt` it is section-split; otherwise each `.txt` stem is a page.
pub fn docs_from_source_files(files: &[SourceFile], lib_name: &str) -> Vec<ParsedDoc> {
    let has_component_dir = files.iter().any(|f| f.is_component_file);

    // Single-file layout: no component dir and a lone llms-full among the files.
    let full = files.iter().find(|f| f.stem == "llms-full");
    if !has_component_dir && let Some(full) = full {
        let non_index: Vec<&SourceFile> = files
            .iter()
            .filter(|f| f.stem != "llms" && f.stem != "index" && f.stem != "llms-full")
            .collect();
        if non_index.is_empty() {
            return parse_single_file(&full.content, lib_name);
        }
    }

    // Per-file layout (components/ or plain top-level stems).
    let mut docs = Vec::new();
    for f in files {
        // Overview from index/llms; skip llms-full when other files exist.
        if f.stem == "llms-full" {
            continue;
        }
        let component =
            if f.is_component_file { Some(slug(&f.stem)) } else { component_from_stem(&f.stem) };
        let title = match &component {
            Some(c) => c.clone(),
            None => lib_name.to_string(),
        };
        docs.push(make_doc(title, f.content.clone(), component));
    }
    if docs.is_empty()
        && let Some(full) = full
    {
        return parse_single_file(&full.content, lib_name);
    }
    docs
}

// ── Source detection ────────────────────────────────────────────────────────

/// Classify the trigger `url`: an existing path on disk → local; a github.com
/// host → GitHub tree; otherwise a website llms URL.
pub fn detect_lib_source(url: &str) -> LibSource {
    if std::path::Path::new(url).exists() {
        return LibSource::LocalDir(url.to_string());
    }
    if let Some(gh) = parse_github_tree_url(url) {
        return gh;
    }
    LibSource::Website(url.to_string())
}

/// Parse a `https://github.com/{owner}/{repo}/tree/{branch}/{path}` URL.
/// Returns `None` when the host is not github.com or the shape doesn't match.
pub fn parse_github_tree_url(url: &str) -> Option<LibSource> {
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("github.com/"))?;
    let mut parts = rest.split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?.to_string();
    let repo = parts.next().filter(|s| !s.is_empty())?.to_string();
    // Accept `tree` or `blob` as the ref marker.
    match parts.next() {
        Some("tree") | Some("blob") => {}
        _ => return None,
    }
    let branch = parts.next().filter(|s| !s.is_empty())?.to_string();
    let path = parts.collect::<Vec<_>>().join("/");
    let path = path.trim_end_matches('/').to_string();
    Some(LibSource::GitHubTree { owner, repo, branch, path })
}

/// GitHub contents API URL for a directory at a given ref.
pub fn github_contents_url(owner: &str, repo: &str, path: &str, branch: &str) -> String {
    if path.is_empty() {
        format!("https://api.github.com/repos/{owner}/{repo}/contents?ref={branch}")
    } else {
        format!("https://api.github.com/repos/{owner}/{repo}/contents/{path}?ref={branch}")
    }
}

// ── Website link parsing ────────────────────────────────────────────────────

/// Extract markdown-link targets that point at `.txt` doc pages from an index.
/// Returns the raw hrefs (e.g. `/llms/components/list.txt`, `cli.txt`).
pub fn extract_doc_links(index: &str) -> Vec<String> {
    let mut links = Vec::new();
    let bytes = index.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Find `](` then read until `)`.
        if bytes[i] == b']' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut j = start;
            while j < bytes.len() && bytes[j] != b')' && bytes[j] != b' ' {
                j += 1;
            }
            if j <= bytes.len() {
                let href = &index[start..j.min(index.len())];
                if is_llms_doc_file(href) && !href.starts_with("http") {
                    links.push(href.to_string());
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    links.sort();
    links.dedup();
    links
}

/// Resolve a possibly-relative doc href against the index URL. Root-absolute
/// (`/llms/x.txt`) resolves against the origin; relative (`cli.txt`) against the
/// index URL's directory.
pub fn resolve_link(index_url: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    let origin = origin_of(index_url);
    if let Some(stripped) = href.strip_prefix('/') {
        return format!("{origin}/{stripped}");
    }
    // Relative to the index URL's directory.
    let dir = index_url.rsplit_once('/').map(|(d, _)| d).unwrap_or(index_url);
    format!("{dir}/{href}")
}

/// The scheme+host of a URL (`https://host.tld`), or the input on failure.
fn origin_of(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or(rest);
        return format!("https://{host}");
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split('/').next().unwrap_or(rest);
        return format!("http://{host}");
    }
    url.to_string()
}

/// Filename stem (kebab) from a URL or path (`/llms/components/list.txt` →
/// `list`).
pub fn stem_from_path(p: &str) -> String {
    let name = p.rsplit('/').next().unwrap_or(p);
    let name = name.split('?').next().unwrap_or(name);
    let stem = name.strip_suffix(".txt").unwrap_or(name);
    slug(stem)
}

// ── Resolvers (fetch + assemble SourceFiles per source) ─────────────────────

/// Find the llms docs root for a local path: the path itself when it ends in
/// `llms` / contains `index.txt` / `llms.txt`, else `<path>/docs/llms`.
pub fn resolve_local_llms_root(path: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(path);
    let looks_like_root = p.file_name().and_then(|n| n.to_str()) == Some("llms")
        || p.join("index.txt").exists()
        || p.join("llms.txt").exists()
        || p.join("llms-full.txt").exists();
    if looks_like_root {
        return p.to_path_buf();
    }
    p.join("docs").join("llms")
}
/// The pages of a local llms root — `root` read as given, never guessed: a
/// manifest that STATES its docs folder (`llms.path`, #341) is read there, and
/// `LibSource::LocalDir` reaches here after resolving its guess.
pub fn local_llms_pages(
    root: &std::path::Path,
    lib_name: &str,
) -> Result<Vec<ResolvedPage>, String> {
    let files = read_local_source_files(root)?;
    let docs = docs_from_source_files(&files, lib_name);
    Ok(pages_from(docs, &files, "local"))
}

/// Whether a discovered file is part of an llms corpus.
///
/// ONE rule, three discoverers. Local walks a directory, github calls the
/// contents API, and the website follows links from an index — but what
/// COUNTS as a doc must not depend on how it was found, or the same library
/// yields different pages by route. This was three separate `.txt` checks that
/// happened to agree; nothing made them.
///
/// `.txt` only, deliberately: the llms convention is `docs/llms/*.txt`, and a
/// library with a rich `docs/` tree and no `docs/llms/` yields nothing — which
/// is correct and confusing, so 02b S7b.4 asks that it be SAID rather than
/// silently widened to markdown.
pub fn is_llms_doc_file(name: &str) -> bool {
    name.ends_with(".txt")
}

/// Read `.txt` files from a local llms root (top level + `components/`).
pub fn read_local_source_files(root: &std::path::Path) -> Result<Vec<SourceFile>, String> {
    if !root.is_dir() {
        return Err(format!("llms root not a directory: {}", root.display()));
    }
    let mut files = Vec::new();
    collect_txt_files(root, false, &mut files);
    let comp = root.join("components");
    if comp.is_dir() {
        collect_txt_files(&comp, true, &mut files);
    }
    if files.is_empty() {
        return Err(format!("no .txt files under {}", root.display()));
    }
    Ok(files)
}

fn collect_txt_files(dir: &std::path::Path, is_component: bool, out: &mut Vec<SourceFile>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(error = %e, dir = %dir.display(), "read_local_source_files: read_dir failed");
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if !path.file_name().and_then(|n| n.to_str()).is_some_and(is_llms_doc_file) {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).map(slug).unwrap_or_default();
        match std::fs::read_to_string(&path) {
            Ok(content) => out.push(SourceFile {
                stem,
                content,
                location: path.to_string_lossy().to_string(),
                is_component_file: is_component,
            }),
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "read_local_source_files: read failed")
            }
        }
    }
}

/// Fetch website llms docs: parse the index for `.txt` links; when links exist,
/// fetch each as a component page; otherwise treat the index as a single file.
/// The `llms-full.txt` that conventionally sits beside an `llms.txt`.
///
/// `None` for any other URL — this is the ONE documented pairing, and deriving
/// speculative siblings from arbitrary paths would be guessing at URLs to
/// fetch. Already pointing at the full text yields `None` too: there is
/// nothing further to reach for.
pub fn sibling_full_text_url(index_url: &str) -> Option<String> {
    let (base, _) = index_url.rsplit_once("/llms.txt")?;
    Some(format!("{base}/llms-full.txt"))
}

pub async fn fetch_website_source_files(index_url: &str) -> Result<Vec<SourceFile>, String> {
    let index = fetch_lib_url_with_timeout(index_url, 15).await?;
    let links = extract_doc_links(&index);
    let index_stem = stem_from_path(index_url);

    if links.is_empty() {
        // Single-file: index IS the content (llms.txt / llms-full.txt).
        let mut files = vec![SourceFile {
            stem: if index_stem.is_empty() { "index".into() } else { index_stem },
            content: index.clone(),
            location: index_url.to_string(),
            is_component_file: false,
        }];
        // The llms.txt convention publishes a SUMMARY (`llms.txt`) beside the
        // full text (`llms-full.txt`), and they are not the same document.
        // MEASURED on dbd: the summary derives 1 page, the full text 43 — the
        // same 43 the local walk and the github tag produce. A caller naming
        // the natural `/llms.txt` would otherwise get the summary and have no
        // way to tell it was not the content.
        //
        // The local route already reads both (`resolve_local_llms_root` looks
        // for either); this is the website route catching up, not a new
        // convention. A 404 means the site publishes only the one file, which
        // is normal — and identical content is deduped, because kavach serves
        // both from the same source and two copies would be two pages.
        if let Some(full_url) = sibling_full_text_url(index_url)
            && let Ok(full) = fetch_lib_url_with_timeout(&full_url, 15).await
            && full.trim() != index.trim()
        {
            files.push(SourceFile {
                stem: "llms-full".into(),
                content: full,
                location: full_url,
                is_component_file: false,
            });
        }
        return Ok(files);
    }

    let mut files = vec![SourceFile {
        stem: "index".into(),
        content: index,
        location: index_url.to_string(),
        is_component_file: false,
    }];
    for href in links {
        let full = resolve_link(index_url, &href);
        let is_component = href.contains("/components/");
        match fetch_lib_url_with_timeout(&full, 15).await {
            Ok(content) => files.push(SourceFile {
                stem: stem_from_path(&href),
                content,
                location: full,
                is_component_file: is_component,
            }),
            Err(e) => {
                tracing::warn!(error = %e, url = %full, "fetch_website_source_files: page fetch failed")
            }
        }
    }
    Ok(files)
}

/// Fetch GitHub-tree llms docs via the contents API. Lists the directory (and
/// `components/` subdir) and downloads each `.txt` via its `download_url`.
pub async fn fetch_github_source_files(
    owner: &str,
    repo: &str,
    branch: &str,
    path: &str,
) -> Result<Vec<SourceFile>, String> {
    let mut files = Vec::new();
    fetch_github_dir(owner, repo, branch, path, false, &mut files).await?;
    // Recurse into components/ if present.
    let comp_path =
        if path.is_empty() { "components".to_string() } else { format!("{path}/components") };
    if let Err(e) = fetch_github_dir(owner, repo, branch, &comp_path, true, &mut files).await {
        tracing::warn!(error = %e, path = %comp_path, "fetch_github_source_files: components/ dir skipped");
    }
    if files.is_empty() {
        return Err(format!("no .txt files at github {owner}/{repo}/{path}@{branch}"));
    }
    Ok(files)
}

async fn fetch_github_dir(
    owner: &str,
    repo: &str,
    branch: &str,
    path: &str,
    is_component: bool,
    out: &mut Vec<SourceFile>,
) -> Result<(), String> {
    let api = github_contents_url(owner, repo, path, branch);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .get(&api)
        .header("User-Agent", "sensei-daemon")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("GitHub API fetch failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API HTTP {} for {api}", resp.status()));
    }
    let body = resp.text().await.map_err(|e| format!("GitHub API read body: {e}"))?;
    let entries: Vec<serde_json::Value> =
        serde_json::from_str(&body).map_err(|e| format!("GitHub API parse: {e}"))?;

    for entry in entries {
        if entry["type"].as_str() != Some("file") {
            continue;
        }
        let name = entry["name"].as_str().unwrap_or("");
        if !is_llms_doc_file(name) {
            continue;
        }
        let Some(download_url) = entry["download_url"].as_str() else { continue };
        match client.get(download_url).header("User-Agent", "sensei-daemon").send().await {
            Ok(r) if r.status().is_success() => match r.text().await {
                Ok(content) => out.push(SourceFile {
                    stem: stem_from_path(name),
                    content,
                    location: download_url.to_string(),
                    is_component_file: is_component,
                }),
                Err(e) => {
                    tracing::warn!(error = %e, url = %download_url, "fetch_github_dir: read body failed")
                }
            },
            Ok(r) => {
                tracing::warn!(status = %r.status(), url = %download_url, "fetch_github_dir: raw fetch non-200")
            }
            Err(e) => {
                tracing::warn!(error = %e, url = %download_url, "fetch_github_dir: raw fetch failed")
            }
        }
    }
    Ok(())
}

/// A page ready to store: derived component + title/summary/content + where it
/// came from (a URL for remote pages, a local path for local pages). The
/// `source_type` (`'local'` vs `'llms.txt'`/`'http'`) already distinguishes a
/// local page from a remote one, so no separate flag is carried.
pub struct ResolvedPage {
    pub doc: ParsedDoc,
    /// Origin location — an http(s) URL, or a local filesystem path.
    pub location: String,
    /// `library_source_type` enum value: `'llms.txt' | 'http' | 'local'`.
    pub source_type: &'static str,
}

/// One pattern entry extracted from a library's documentation
/// (M10, sensei-core#110): a patterns-section doc, ready to store as
/// a separately retrievable page (`component = 'patterns'`) so
/// `match_pattern` can surface library patterns beside workspace
/// detections.
#[derive(Debug, Clone, PartialEq)]
pub struct PatternEntry {
    pub name: String,
    pub summary: String,
    pub content: String,
    pub location: String,
    pub source_type: &'static str,
}

/// Extract pattern entries from resolved pages. A page qualifies when
/// its title or component names patterns (case-insensitive contains
/// "pattern"); the entry name is the component when present, else the
/// title, with a leading `Patterns:`/`Pattern:` label stripped.
/// Deduped by name (first wins). Pure — the caller stores entries.
pub fn extract_pattern_entries(pages: &[ResolvedPage]) -> Vec<PatternEntry> {
    fn clean_name(raw: &str) -> String {
        let s = raw.trim();
        let lower = s.to_ascii_lowercase();
        for prefix in ["patterns:", "pattern:", "patterns -", "pattern -"] {
            if let Some(rest) = lower.strip_prefix(prefix) {
                let _ = rest;
                return s[prefix.len()..].trim().to_string();
            }
        }
        // Bare leading word ("Patterns Foo" / "Pattern Foo"): strip only
        // when a separator follows, never inside a longer word.
        for word in ["patterns", "pattern"] {
            if let Some(rest) = lower.strip_prefix(word)
                && (rest.is_empty() || rest.starts_with([' ', '-', ':']))
            {
                return s[word.len()..].trim_start_matches([' ', '-', ':']).trim().to_string();
            }
        }
        s.to_string()
    }

    let mut out: Vec<PatternEntry> = Vec::new();
    for page in pages {
        let marked = page.doc.title.to_ascii_lowercase().contains("pattern")
            || page
                .doc
                .component
                .as_deref()
                .is_some_and(|c| c.to_ascii_lowercase().contains("pattern"));
        if !marked {
            continue;
        }
        let raw = page.doc.component.as_deref().unwrap_or(&page.doc.title);
        let mut name = clean_name(raw);
        if name.is_empty() {
            name = page.doc.title.trim().to_string();
        }
        if out.iter().any(|e: &PatternEntry| e.name == name) {
            continue;
        }
        out.push(PatternEntry {
            name,
            summary: page.doc.summary.clone(),
            content: page.doc.content.clone(),
            location: page.location.clone(),
            source_type: page.source_type,
        });
    }
    out
}

/// Resolve a [`LibSource`] to a set of storable pages (fetch + parse). Async
/// because website/GitHub sources hit the network; local is filesystem-only.
pub async fn resolve_library_pages(
    source: &LibSource,
    lib_name: &str,
) -> Result<Vec<ResolvedPage>, String> {
    match source {
        LibSource::LocalDir(path) => local_llms_pages(&resolve_local_llms_root(path), lib_name),
        LibSource::Website(url) => {
            let files = fetch_website_source_files(url).await?;
            let docs = docs_from_source_files(&files, lib_name);
            Ok(pages_from(docs, &files, "llms.txt"))
        }
        LibSource::GitHubTree { owner, repo, branch, path } => {
            let files = fetch_github_source_files(owner, repo, branch, path).await?;
            let docs = docs_from_source_files(&files, lib_name);
            Ok(pages_from(docs, &files, "http"))
        }
    }
}

/// Attach a source location to each derived doc. A doc's location is the source
/// file whose derived component matches; falls back to the first file (index).
fn pages_from(
    docs: Vec<ParsedDoc>,
    files: &[SourceFile],
    source_type: &'static str,
) -> Vec<ResolvedPage> {
    let default_loc = files.first().map(|f| f.location.clone()).unwrap_or_default();
    docs.into_iter()
        .map(|doc| {
            let location = doc
                .component
                .as_ref()
                .and_then(|c| {
                    files.iter().find(|f| {
                        let stem_comp = if f.is_component_file {
                            slug(&f.stem)
                        } else {
                            component_from_stem(&f.stem).unwrap_or_default()
                        };
                        &stem_comp == c
                    })
                })
                .map(|f| f.location.clone())
                .unwrap_or_else(|| default_loc.clone());
            ResolvedPage { doc, location, source_type }
        })
        .collect()
}

pub fn clean_version(v: &str) -> String {
    v.trim_start_matches('^')
        .trim_start_matches('~')
        .trim_start_matches(">=")
        .trim_start_matches("<=")
        .trim_start_matches('>')
        .trim_start_matches('<')
        .trim_start_matches('=')
        .trim()
        .to_string()
}

fn parse_pep508(spec: &str) -> (String, String) {
    // "requests>=2.28" → ("requests", "2.28")
    let parts: Vec<&str> = spec.splitn(2, ['>', '<', '=', '!', '[']).collect();
    let name = parts[0].trim().to_string();
    let version =
        if parts.len() > 1 { clean_version(parts[1].trim_start_matches('=')) } else { "*".into() };
    (name, version)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── CodeQL #1: a library URL may only reach the public internet ─────────

    #[tokio::test]
    async fn a_library_url_must_be_http_to_a_public_address() {
        for url in [
            "file:///etc/passwd",
            "ftp://93.184.216.34/x",
            "http://127.0.0.1:7744/api",
            "http://[::1]/",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5/",
            "http://localhost/",
            "not a url",
        ] {
            assert!(public_target(url).await.is_err(), "{url} must be refused");
        }
        let ok = public_target("http://93.184.216.34/llms.txt").await.expect("a public literal");
        assert_eq!(ok.1.ip().to_string(), "93.184.216.34");
    }

    #[tokio::test]
    async fn a_redirect_to_an_internal_address_is_refused() {
        let base = reqwest::Url::parse("https://93.184.216.34/docs/").unwrap();
        assert!(redirect_target(&base, "http://127.0.0.1/secret").await.is_err());
        assert!(redirect_target(&base, "http://169.254.169.254/").await.is_err());
        let next =
            redirect_target(&base, "llms.txt").await.expect("a relative hop on a public host");
        assert_eq!(next.0.as_str(), "https://93.184.216.34/docs/llms.txt");
    }

    #[test]
    fn parse_llms_txt_sections() {
        let content = "# Overview\nThis is a test lib.\n\n## Components\nButton, Card\n\n# API\nSome API docs.";
        let docs = parse_llms_txt(content, "test-lib");
        assert!(docs.len() >= 2);
        assert_eq!(docs[0].title, "Overview");
    }

    #[test]
    fn clean_semver() {
        assert_eq!(clean_version("^1.2.3"), "1.2.3");
        assert_eq!(clean_version("~0.8"), "0.8");
        assert_eq!(clean_version(">=2.0"), "2.0");
    }

    #[test]
    fn parse_pep508_spec() {
        let (name, ver) = parse_pep508("requests>=2.28");
        assert_eq!(name, "requests");
        assert_eq!(ver, "2.28");

        let (name, ver) = parse_pep508("flask");
        assert_eq!(name, "flask");
        assert_eq!(ver, "*");
    }

    // ── local-source detection (1a Step 2) ─────────────────────────────
    //
    // Local-protocol deps (npm `link:`/`workspace:`/`file:`, Cargo `path=`)
    // must be tagged so extract_deps routes them to folder_dependencies
    // instead of writing them as external libraries.

    #[test]
    fn npm_local_source_recognises_link_workspace_file() {
        assert_eq!(npm_local_source("link:../actions"), Some("../actions".to_string()));
        assert_eq!(npm_local_source("workspace:*"), Some("*".to_string()));
        assert_eq!(npm_local_source("workspace:^1.2.3"), Some("^1.2.3".to_string()));
        assert_eq!(npm_local_source("file:./local-tgz.tgz"), Some("./local-tgz.tgz".to_string()));
    }

    #[test]
    fn npm_local_source_ignores_registry_and_git_versions() {
        assert_eq!(npm_local_source("^1.2.3"), None);
        assert_eq!(npm_local_source("~0.8.0"), None);
        assert_eq!(npm_local_source("*"), None);
        assert_eq!(npm_local_source("github:owner/repo"), None);
        assert_eq!(npm_local_source("git+https://example.com/pkg.git"), None);
    }

    #[test]
    fn cargo_local_source_reads_path_key() {
        let v: toml::Value = toml::from_str(r#"path = "../actions""#).unwrap();
        // toml::from_str returns a table containing the key; wrap so the
        // helper sees the same shape as it would inline in the dep table.
        assert_eq!(cargo_local_source(&v), Some("../actions".to_string()));
    }

    #[test]
    fn cargo_local_source_none_for_registry_string_dep() {
        let v = toml::Value::String("1.2.3".into());
        assert_eq!(cargo_local_source(&v), None);
    }

    #[test]
    fn cargo_local_source_reads_path_even_with_version_present() {
        let src = r#"
            version = "1.2.3"
            path = "../actions"
        "#;
        let v: toml::Value = toml::from_str(src).unwrap();
        assert_eq!(cargo_local_source(&v), Some("../actions".to_string()));
    }

    // ── ecosystem parsers (1a Step 2) ──────────────────────────────────

    #[test]
    fn parse_npm_deps_tags_link_and_workspace_versions() {
        let pkg: serde_json::Value = serde_json::json!({
            "dependencies": {
                "d3": "^7.0.0",
                "@rokkit/actions": "link:../actions",
                "@rokkit/states": "workspace:*",
            },
            "devDependencies": {
                "vitest": "^1.0.0"
            }
        });
        let deps = parse_npm_deps(&pkg);
        assert_eq!(deps.len(), 4);
        let by_name = |n: &str| deps.iter().find(|d| d.lib_name == n).unwrap();
        assert_eq!(by_name("d3").local_source, None);
        assert!(!by_name("d3").dev);
        assert_eq!(by_name("@rokkit/actions").local_source, Some("../actions".into()));
        assert_eq!(by_name("@rokkit/states").local_source, Some("*".into()));
        assert!(by_name("vitest").dev);
    }

    #[test]
    fn parse_cargo_deps_tags_path_dep_and_reads_string_version() {
        let src = r#"
            [dependencies]
            serde = "1.0"
            senseid = { path = "../senseid" }
            gateway = { version = "0.2", path = "../gateway" }
            tracing = { version = "0.1" }

            [dev-dependencies]
            tempfile = "3"
        "#;
        let cargo: toml::Value = toml::from_str(src).unwrap();
        let deps = parse_cargo_deps(&cargo);
        assert_eq!(deps.len(), 5);
        let by_name = |n: &str| deps.iter().find(|d| d.lib_name == n).unwrap();
        assert_eq!(by_name("serde").local_source, None);
        assert!(!by_name("serde").dev);
        assert_eq!(by_name("senseid").local_source, Some("../senseid".into()));
        assert_eq!(by_name("gateway").local_source, Some("../gateway".into()));
        assert_eq!(by_name("tracing").local_source, None);
        assert!(by_name("tempfile").dev);
    }

    #[test]
    fn parse_pyproject_deps_reads_pep621_dependencies() {
        let src = r#"
            [project]
            name = "example"
            dependencies = [
                "requests>=2.28",
                "flask",
            ]
        "#;
        let pyp: toml::Value = toml::from_str(src).unwrap();
        let deps = parse_pyproject_deps(&pyp);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].lib_name, "requests");
        assert_eq!(deps[0].local_source, None);
        assert_eq!(deps[1].lib_name, "flask");
    }

    // ── source_type detection (existing) ────────────────────────────────

    #[test]
    fn detect_llms_txt() {
        // Must be the exact enum label 'llms.txt' (dotted), not "llms-txt".
        assert_eq!(detect_source_type("https://example.com/llms.txt", ""), "llms.txt");
        assert_eq!(detect_source_type("https://example.com/llms-full.txt", ""), "llms.txt");
        assert_eq!(detect_source_type("https://example.com/README.md", "# Hi"), "markdown");
    }

    // ── slug / component derivation ─────────────────────────────────────────

    #[test]
    fn slug_basics() {
        assert_eq!(slug("Global options"), "global-options");
        assert_eq!(slug("dbd deploy"), "dbd-deploy");
        assert_eq!(slug("  File path → entity name "), "file-path-entity-name");
        assert_eq!(slug("Commands"), "commands");
    }

    #[test]
    fn component_from_heading_strips_lib_token() {
        assert_eq!(component_from_heading("dbd deploy", "dbd"), "deploy");
        assert_eq!(
            component_from_heading("### dbd deploy".trim_start_matches('#').trim(), "dbd"),
            "deploy"
        );
        assert_eq!(component_from_heading("Commands", "dbd"), "commands");
        assert_eq!(component_from_heading("Global options", "dbd"), "global-options");
        // A heading that is only the lib name keeps it (never empty).
        assert_eq!(component_from_heading("dbd", "dbd"), "dbd");
    }

    #[test]
    fn component_from_stem_maps_overview_and_files() {
        assert_eq!(component_from_stem("index"), None);
        assert_eq!(component_from_stem("llms"), None);
        assert_eq!(component_from_stem("llms-full"), None);
        assert_eq!(component_from_stem("cli"), Some("cli".to_string()));
        assert_eq!(component_from_stem("List"), Some("list".to_string()));
    }

    // ── single-file section split ───────────────────────────────────────────

    #[test]
    fn single_file_split_yields_component_pages_and_overview() {
        let content = "\
# dbd — Full Reference

> A CLI for schemas as code.

## Commands

### Global options

Flags that apply everywhere.

### dbd deploy

Applies pending changes to the target database.
Use --dry-run to preview.
";
        let docs = parse_single_file(content, "dbd");

        // Overview page (no component) from the title + preamble.
        let overview = docs.iter().find(|d| d.component.is_none()).expect("overview page");
        assert_eq!(overview.title, "dbd — Full Reference");
        assert!(overview.content.contains("CLI for schemas as code"));

        // `### dbd deploy` → component "deploy" with the deploy body.
        let deploy =
            docs.iter().find(|d| d.component.as_deref() == Some("deploy")).expect("deploy page");
        assert!(deploy.content.contains("Applies pending changes"));

        // `## Commands` → "commands", `### Global options` → "global-options".
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("commands")));
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("global-options")));
    }

    // ── per-file layout via SourceFiles ─────────────────────────────────────

    #[test]
    fn per_file_layout_maps_components_and_overview() {
        let files = vec![
            SourceFile {
                stem: "index".into(),
                content: "# Overview\nAll about the lib.".into(),
                location: "/x/index.txt".into(),
                is_component_file: false,
            },
            SourceFile {
                stem: "list".into(),
                content: "# List\nA vertical list.".into(),
                location: "/x/components/list.txt".into(),
                is_component_file: true,
            },
            SourceFile {
                stem: "cli".into(),
                content: "# CLI\nThe CLI.".into(),
                location: "/x/cli.txt".into(),
                is_component_file: false,
            },
        ];
        let docs = docs_from_source_files(&files, "rokkit");

        assert!(docs.iter().any(|d| d.component.is_none()), "index → overview");
        assert_eq!(
            docs.iter()
                .find(|d| d.component.as_deref() == Some("list"))
                .map(|d| d.content.contains("vertical list")),
            Some(true),
        );
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("cli")), "cli.txt → cli");
    }

    #[test]
    fn source_files_prefer_component_dir_over_llms_full() {
        // components/ present ⇒ per-file layout wins even if llms-full exists.
        let files = vec![
            SourceFile {
                stem: "llms-full".into(),
                content: "# X\n## y\nbody".into(),
                location: "/x/llms-full.txt".into(),
                is_component_file: false,
            },
            SourceFile {
                stem: "button".into(),
                content: "# Button\nA button.".into(),
                location: "/x/components/button.txt".into(),
                is_component_file: true,
            },
        ];
        let docs = docs_from_source_files(&files, "rokkit");
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("button")));
        // llms-full is skipped when other files exist.
        assert!(!docs.iter().any(|d| d.component.as_deref() == Some("y")));
    }

    #[test]
    fn source_files_single_llms_full_is_section_split() {
        let files = vec![SourceFile {
            stem: "llms-full".into(),
            content: "# dbd\n> lead\n## Commands\n### dbd deploy\nbody".into(),
            location: "/x/llms-full.txt".into(),
            is_component_file: false,
        }];
        let docs = docs_from_source_files(&files, "dbd");
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("deploy")));
        assert!(docs.iter().any(|d| d.component.is_none()));
    }

    // ── local directory layout (tempfile) ───────────────────────────────────

    #[test]
    fn read_local_source_files_from_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::write(root.join("index.txt"), "# Overview\nlib docs").unwrap();
        std::fs::write(root.join("cli.txt"), "# CLI\ncli docs").unwrap();
        let comp = root.join("components");
        std::fs::create_dir_all(&comp).unwrap();
        std::fs::write(comp.join("list.txt"), "# List\nlist docs").unwrap();

        let files = read_local_source_files(root).expect("read files");
        let docs = docs_from_source_files(&files, "rokkit");

        // components/list.txt → component "list"
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("list")), "list component");
        // index.txt → overview (None)
        assert!(docs.iter().any(|d| d.component.is_none()), "overview");
        // cli.txt top-level → component "cli"
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("cli")), "cli component");
    }

    #[test]
    fn resolve_local_llms_root_variants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // A dir with index.txt is itself the root.
        std::fs::write(root.join("index.txt"), "x").unwrap();
        assert_eq!(resolve_local_llms_root(root.to_str().unwrap()), root.to_path_buf());

        // A repo root without llms markers → <path>/docs/llms.
        let repo = tempfile::tempdir().unwrap();
        let expected = repo.path().join("docs").join("llms");
        assert_eq!(resolve_local_llms_root(repo.path().to_str().unwrap()), expected);
    }

    // ── GitHub / website URL parsing (pure, no network) ─────────────────────

    #[test]
    fn an_html_response_to_a_txt_request_is_a_miss_not_content() {
        // MEASURED: `kavach.vercel.app` is an unrelated application whose SPA
        // answers 200 text/html for every path. Fetching `/llms.txt` from it
        // returned 1,206 bytes of that app's homepage, which was stored as
        // kavach's documentation. Status code alone cannot tell.
        assert!(looks_like_html(Some("text/html; charset=utf-8"), "<!DOCTYPE html>"));
        // Mislabelled HTML is still HTML — sniff the body too.
        assert!(looks_like_html(Some("text/plain"), "<!doctype html>\n<html>"));
        assert!(looks_like_html(None, "  <html lang=\"en\">"));

        // Permissive otherwise: a static host may omit the header or send
        // octet-stream, and neither is grounds to reject real content.
        assert!(!looks_like_html(Some("text/plain; charset=utf-8"), "# dbd\n\nIntro."));
        assert!(!looks_like_html(None, "# dbd\n\nIntro."));
        assert!(!looks_like_html(Some("application/octet-stream"), "# dbd"));
        // A doc that merely MENTIONS html is not html.
        assert!(!looks_like_html(Some("text/plain"), "# Guide\n\nUse <html> tags like so."));
        // Multi-byte characters near the sniff boundary must not panic —
        // rokkit's index has an em-dash at byte 198 and the first cut at this
        // sliced by BYTE, which panicked mid-character.
        let wide = format!("{}— tail", "x".repeat(198));
        assert!(!looks_like_html(Some("text/plain"), &wide));
        assert!(!looks_like_html(None, "———————"));
    }

    #[test]
    fn all_three_routes_agree_on_what_counts_as_a_doc() {
        // The rule used to be written three times — a filesystem extension
        // check, a github filename check, a website href check. They agreed by
        // coincidence, and adding `.md` to any one would have made the same
        // library yield different pages depending on how it was discovered.
        assert!(is_llms_doc_file("index.txt"));
        assert!(is_llms_doc_file("components/list.txt"));
        assert!(is_llms_doc_file("https://x.dev/docs/llms/llms-full.txt"));
        // Markdown is NOT part of the corpus (02b S7b.4). rokkit ships
        // `docs/llms/component-blueprint.md` and no route ingests it —
        // verified against the live data, all three agree on zero.
        assert!(!is_llms_doc_file("component-blueprint.md"));
        assert!(!is_llms_doc_file("README.md"));
        assert!(!is_llms_doc_file("notes"));
    }

    #[test]
    fn a_hash_comment_inside_a_code_fence_survives() {
        // MEASURED on dbd's llms-full.txt: the splitter scans lines and treats
        // any `# ` as a markdown title, then CONTINUEs — so every shell comment
        // inside a ```sh block was silently deleted. Three code examples lost
        // the labels distinguishing them and four lines documenting
        // --no-cache/--clear-cache vanished. The page still looked complete.
        let content = "# dbd\n\nIntro.\n\n## GitHub source\n\n```sh\n# Shorthand\ndbd inspect --source a/b\n\n# With branch/tag\ndbd apply --source a/b@v2.1\n```\n";
        let docs = parse_single_file(content, "dbd");
        let sec = docs.iter().find(|d| d.title == "GitHub source").expect("section");
        assert!(sec.content.contains("# Shorthand"), "comment dropped: {:?}", sec.content);
        assert!(sec.content.contains("# With branch/tag"), "comment dropped: {:?}", sec.content);
    }

    #[test]
    fn a_heading_inside_a_code_fence_does_not_start_a_new_page() {
        // The same scan would split a document on a `## ` that is sample
        // markdown inside a fence, inventing a page from an example.
        let content =
            "# lib\n\nIntro.\n\n## Usage\n\n```md\n## Not A Real Section\nexample\n```\n\nafter\n";
        let docs = parse_single_file(content, "lib");
        assert!(
            !docs.iter().any(|d| d.title == "Not A Real Section"),
            "a fenced example became a page: {:?}",
            docs.iter().map(|d| &d.title).collect::<Vec<_>>()
        );
        let usage = docs.iter().find(|d| d.title == "Usage").expect("Usage");
        assert!(usage.content.contains("## Not A Real Section"), "fenced sample lost");
    }

    #[test]
    fn the_full_text_sibling_is_derived_only_for_the_documented_pairing() {
        // MEASURED on dbd: /llms.txt derives 1 page, /llms-full.txt derives 43
        // — the same 43 the local walk and the github tag give. Naming the
        // natural URL must not silently return the summary.
        assert_eq!(
            sibling_full_text_url("https://dbd.sensei-hq.com/llms.txt").as_deref(),
            Some("https://dbd.sensei-hq.com/llms-full.txt")
        );
        assert_eq!(
            sibling_full_text_url("https://x.dev/docs/llms/llms.txt").as_deref(),
            Some("https://x.dev/docs/llms/llms-full.txt")
        );
        // Already the full text — nothing further to reach for.
        assert_eq!(sibling_full_text_url("https://x.dev/llms-full.txt"), None);
        // Any other path: no speculative sibling. Guessing URLs to fetch is
        // how a route starts 404ing its way around a site.
        assert_eq!(sibling_full_text_url("https://x.dev/docs/index.txt"), None);
        assert_eq!(sibling_full_text_url("https://x.dev/"), None);
    }

    #[test]
    fn parse_github_tree_url_ok() {
        let s = parse_github_tree_url("https://github.com/devuser/rokkit/tree/main/docs/llms");
        assert_eq!(
            s,
            Some(LibSource::GitHubTree {
                owner: "devuser".into(),
                repo: "rokkit".into(),
                branch: "main".into(),
                path: "docs/llms".into(),
            })
        );
        // blob works too; trailing slash trimmed.
        let s = parse_github_tree_url("https://github.com/o/r/blob/dev/a/b/");
        assert_eq!(
            s,
            Some(LibSource::GitHubTree {
                owner: "o".into(),
                repo: "r".into(),
                branch: "dev".into(),
                path: "a/b".into(),
            })
        );
        // Non-github and malformed → None.
        assert_eq!(parse_github_tree_url("https://example.com/x"), None);
        assert_eq!(parse_github_tree_url("https://github.com/only-owner"), None);
    }

    #[test]
    fn github_contents_url_shape() {
        assert_eq!(
            github_contents_url("o", "r", "docs/llms", "main"),
            "https://api.github.com/repos/o/r/contents/docs/llms?ref=main"
        );
        assert_eq!(
            github_contents_url("o", "r", "", "main"),
            "https://api.github.com/repos/o/r/contents?ref=main"
        );
    }

    #[test]
    fn detect_lib_source_classifies() {
        assert!(matches!(
            detect_lib_source("https://github.com/o/r/tree/main/docs/llms"),
            LibSource::GitHubTree { .. }
        ));
        assert!(matches!(
            detect_lib_source("https://rokkit.sensei-hq.com/llms/index.txt"),
            LibSource::Website(_)
        ));
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(detect_lib_source(dir.path().to_str().unwrap()), LibSource::LocalDir(_)));
    }

    #[test]
    fn extract_and_resolve_links() {
        let index = "\
# Index
See [cli.txt](/llms/cli.txt) — CLI reference
- [List](/llms/components/list.txt) — vertical list
- [rel](guides/getting-started.txt) — relative
- [ext](https://other.com/x.txt) — external (ignored, absolute)
- [dir](/llms/packages/) — not a .txt (ignored)
";
        let links = extract_doc_links(index);
        assert!(links.contains(&"/llms/cli.txt".to_string()));
        assert!(links.contains(&"/llms/components/list.txt".to_string()));
        assert!(links.contains(&"guides/getting-started.txt".to_string()));
        assert!(!links.iter().any(|l| l.ends_with("packages/")));

        let base = "https://rokkit.sensei-hq.com/llms/index.txt";
        assert_eq!(
            resolve_link(base, "/llms/components/list.txt"),
            "https://rokkit.sensei-hq.com/llms/components/list.txt"
        );
        assert_eq!(
            resolve_link(base, "guides/getting-started.txt"),
            "https://rokkit.sensei-hq.com/llms/guides/getting-started.txt"
        );
        assert_eq!(resolve_link(base, "https://x/y.txt"), "https://x/y.txt");
    }

    #[test]
    fn stem_from_path_extracts_kebab() {
        assert_eq!(stem_from_path("/llms/components/list.txt"), "list");
        assert_eq!(stem_from_path("cli.txt"), "cli");
        assert_eq!(stem_from_path("https://x/llms/index.txt?ref=1"), "index");
    }

    // Real-corpus smoke checks — ignored by default (path-dependent on local
    // dev checkouts); run with `--ignored` to verify against the actual repos.
    #[test]
    #[ignore]
    fn real_dbd_single_file_has_deploy_component() {
        let root = resolve_local_llms_root("/Users/dev/Developer/dbd-rs");
        let files = read_local_source_files(&root).expect("dbd llms files");
        let docs = docs_from_source_files(&files, "dbd");
        let deploy =
            docs.iter().find(|d| d.component.as_deref() == Some("deploy")).expect("deploy page");
        assert!(deploy.content.contains("deploy"), "deploy body present");
        assert!(docs.iter().any(|d| d.component.is_none()), "overview present");
    }

    #[test]
    #[ignore]
    fn real_rokkit_per_file_has_list_component() {
        let root = resolve_local_llms_root("/Users/dev/Developer/rokkit");
        let files = read_local_source_files(&root).expect("rokkit llms files");
        let docs = docs_from_source_files(&files, "rokkit");
        assert!(docs.iter().any(|d| d.component.as_deref() == Some("list")), "list component");
        assert!(
            docs.iter().any(|d| d.component.as_deref() == Some("cli")),
            "cli top-level component"
        );
        assert!(docs.iter().any(|d| d.component.is_none()), "index overview");
    }

    fn resolved(title: &str, component: Option<&str>) -> ResolvedPage {
        ResolvedPage {
            doc: ParsedDoc {
                title: title.into(),
                summary: "sum".into(),
                content: "body".into(),
                component: component.map(str::to_string),
            },
            location: "https://example.test/docs".into(),
            source_type: "llms.txt",
        }
    }

    #[test]
    fn extract_pattern_entries_finds_pattern_sections_and_dedupes() {
        let pages = vec![
            resolved("Getting Started", Some("intro")),
            resolved("Patterns", Some("Patterns: Repository")),
            resolved("Patterns: Repository", None),
            resolved("The Patternsmith Guide", None),
        ];
        let entries = extract_pattern_entries(&pages);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["Repository", "The Patternsmith Guide"],
            "label stripped; duplicate Repository deduped; Patternsmith (pattern inside a word) kept whole"
        );
    }
}
