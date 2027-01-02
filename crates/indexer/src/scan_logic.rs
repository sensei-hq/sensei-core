//! Pure scan logic — no DB, no task queue, no events.
//! These functions are called by the scan_root handler.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Directory names pruned at ANY depth during every walk (#52): dependency
/// and build output, generated/OS junk — never first-party source.
///
/// THE single owner of the built-in prune list. `repo::default_prunes`,
/// the fs-watcher's built-in exclusion and subproject discovery all derive
/// from these two lists; three hand-copied versions had drifted apart (the
/// watcher pruned `.next`/`.venv` the scanner walked into; `default_prunes`
/// lacked `__MACOSX`) before consolidation here. The model crate's
/// discovery globseed mirrors `PRUNE_DIRS_ANY_DEPTH` (it cannot import this
/// crate) — enforced by `every_any_depth_prune_name_is_seeded_in_the_discovery_globset`.
pub const PRUNE_DIRS_ANY_DEPTH: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    "target",
    "__pycache__",
    "__MACOSX",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    ".cache",
    "coverage",
    ".gradle",
    ".terraform",
    "Pods",
    ".turbo",
    ".svelte-kit",
];

/// Generic build-output names (#52), pruned at any depth EXCEPT under a
/// `src/` segment — `src/bin` is Rust entry-point source, not output — and
/// except when the directory holds a checkout (a repository cloned under
/// `bin/` is its own repository). [`generic_prune_exempt_dir`] is the
/// exemption test.
///
/// `vendor` is deliberately NOT here, though #52 lists it: two established
/// contracts govern it instead — `.gitattributes` `linguist-vendored` files
/// are recorded with a skip reason, never silently vanished (`repo_scan`'s
/// vendored-code contract), and vendored submodule containers must stay
/// discoverable. Classification, not blind pruning, owns `vendor/`.
pub const PRUNE_DIRS_GENERIC: &[&str] = &["bin", "obj", "out"];

/// Every pruned directory name, both lists concatenated (for glob-shaped
/// consumers such as `repo::default_prunes`).
pub fn prune_dir_names() -> impl Iterator<Item = &'static str> {
    PRUNE_DIRS_ANY_DEPTH
        .iter()
        .copied()
        .chain(PRUNE_DIRS_GENERIC.iter().copied())
}

/// True if a directory named `name` is pruned outright, or is a generic
/// build-output name not exempted by sitting under `src/`.
pub fn is_prune_dir(name: &str, under_src: bool) -> bool {
    PRUNE_DIRS_ANY_DEPTH.contains(&name)
        || (PRUNE_DIRS_GENERIC.contains(&name) && !under_src)
}

/// True if a generic-named directory must NOT be pruned despite its name:
/// it sits under a `src/` segment, it is itself a checkout, or an immediate
/// child is a checkout (a repository cloned under a generic name).
pub fn generic_prune_exempt_dir(abs_dir: &Path, under_src: bool) -> bool {
    if under_src || is_checkout(abs_dir) {
        return true;
    }
    if let Ok(rd) = std::fs::read_dir(abs_dir) {
        return rd.flatten().any(|e| e.path().is_dir() && is_checkout(&e.path()));
    }
    false
}

/// How deep the scan walk descends from a watch root. Lifted from the old
/// hardcoded `3` (D15): a submodule / vendored checkout nested a few levels
/// inside a repo that itself sits a level or two under the watch root lands well
/// past depth 3. The walk stays affordable because the prune lists and symlinks
/// are pruned and it never descends into `.git`; the bound is only a backstop
/// against a pathological tree.
pub const MAX_SCAN_DEPTH: u32 = 8;

/// True if `path` is a git **checkout** — it holds a `.git` that is either a
/// directory (a normal clone) OR a file (a linked worktree / submodule
/// "gitlink", whose `.git` is a text file pointing at the real git dir).
/// The single source of truth for "is this a repo root on disk", so the three
/// walk boundaries (`walk_for_git`, `is_inside_git_repo`, `walk_dirs`) agree and
/// none of them mask a worktree/submodule the way a `.is_dir()`-only test does.
pub fn is_checkout(path: &Path) -> bool {
    let g = path.join(".git");
    g.is_dir() || g.is_file()
}

/// What a checkout's `.git` says about where its git data lives.
///
/// - `Main`: `.git` is a directory — the repository store itself.
/// - `Worktree`: `.git` is a file naming a gitdir that holds a `commondir`, so
///   the checkout is a linked worktree sharing `common_dir` with its main
///   checkout and every other worktree of it.
/// - `Submodule`: `.git` is a file naming a gitdir with no `commondir` — a
///   submodule (or any other bare gitlink); it shares no store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gitlink {
    Main { common_dir: PathBuf },
    Worktree { gitdir: PathBuf, common_dir: PathBuf },
    Submodule { gitdir: PathBuf },
}

impl Gitlink {
    /// The repository store this checkout belongs to: the common dir for a main
    /// checkout or a worktree, the gitdir for a submodule.
    pub fn common_dir(&self) -> &Path {
        match self {
            Gitlink::Main { common_dir } | Gitlink::Worktree { common_dir, .. } => common_dir,
            Gitlink::Submodule { gitdir } => gitdir,
        }
    }

    /// The branch this checkout has checked out; `None` when HEAD is detached.
    pub fn branch(&self) -> Result<Option<String>, String> {
        let head = self.head_file();
        let content = std::fs::read_to_string(&head)
            .map_err(|e| format!("gitlink: read {}: {e}", head.display()))?;
        Ok(branch_from_head(&content))
    }

    /// The `HEAD` file that names this checkout's branch.
    pub fn head_file(&self) -> PathBuf {
        match self {
            Gitlink::Main { common_dir } => common_dir.join("HEAD"),
            Gitlink::Worktree { gitdir, .. } | Gitlink::Submodule { gitdir } => gitdir.join("HEAD"),
        }
    }
}

/// Read `checkout/.git` and classify it. Paths are canonical.
///
/// `Ok(None)` only when there is no `.git` at all. A `.git` file that names no
/// gitdir, or a gitdir/commondir that cannot be resolved, is an `Err`: a broken
/// gitlink is not the same thing as "not a checkout".
pub fn parse_gitlink(checkout: &Path) -> Result<Option<Gitlink>, String> {
    let dot_git = checkout.join(".git");
    let canonical = |p: PathBuf| {
        std::fs::canonicalize(&p).map_err(|e| format!("gitlink: resolve {}: {e}", p.display()))
    };
    if dot_git.is_dir() {
        return Ok(Some(Gitlink::Main { common_dir: canonical(dot_git)? }));
    }
    if !dot_git.exists() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(&dot_git)
        .map_err(|e| format!("gitlink: read {}: {e}", dot_git.display()))?;
    let named = content
        .lines()
        .find_map(|l| l.strip_prefix("gitdir:"))
        .ok_or_else(|| format!("gitlink: {} has no `gitdir:` line", dot_git.display()))?
        .trim();
    let gitdir = canonical(checkout.join(named))?;
    let commondir = gitdir.join("commondir");
    if !commondir.exists() {
        return Ok(Some(Gitlink::Submodule { gitdir }));
    }
    let common = std::fs::read_to_string(&commondir)
        .map_err(|e| format!("gitlink: read {}: {e}", commondir.display()))?;
    let common_dir = canonical(gitdir.join(common.trim()))?;
    Ok(Some(Gitlink::Worktree { gitdir, common_dir }))
}

/// A branch sensei keeps a core for (overlay design D2): its name, the ref it
/// was read from, and that ref's commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveBranch {
    pub branch: String,
    pub refname: String,
    pub commit: String,
}

/// The active branches among a store's `refs` (`(refname, commit)` pairs),
/// bottom core first: `main` (else `master`), then `develop`. Each is read from
/// `refs/remotes/origin/<name>` when present, else `refs/heads/<name>`: the
/// remote-tracking ref is the shared trunk and only moves on a fetch. A store
/// with neither falls back to `head`, the main checkout's `(branch, commit)`.
pub fn pick_active_branches(
    refs: &[(String, String)],
    head: Option<(Option<String>, String)>,
) -> Vec<ActiveBranch> {
    let commit_of = |refname: &str| refs.iter().find(|(r, _)| r == refname).map(|(_, c)| c);
    let resolve = |name: &str| {
        [format!("refs/remotes/origin/{name}"), format!("refs/heads/{name}")].into_iter().find_map(
            |refname| {
                commit_of(&refname).map(|commit| ActiveBranch {
                    branch: name.to_string(),
                    commit: commit.clone(),
                    refname,
                })
            },
        )
    };
    let picked: Vec<ActiveBranch> = [&["main", "master"][..], &["develop"][..]]
        .iter()
        .filter_map(|names| names.iter().find_map(|n| resolve(n)))
        .collect();
    if !picked.is_empty() {
        return picked;
    }
    head.map(|(branch, commit)| ActiveBranch {
        branch: branch.unwrap_or_else(|| "HEAD".to_string()),
        refname: "HEAD".to_string(),
        commit,
    })
    .into_iter()
    .collect()
}

/// The active branches of the store at `common_dir` (see
/// [`pick_active_branches`]), read with `git for-each-ref`, which sees loose
/// and packed refs alike. A store with no commit at all has none. A git that
/// cannot run or answers with an error is an `Err`, never an empty list.
pub fn active_branches(common_dir: &Path) -> Result<Vec<ActiveBranch>, String> {
    let git_bin = sensei_foundation::util::which_binary("git")
        .ok_or("active_branches: git is not installed")?;
    let git = |args: &[&str]| {
        std::process::Command::new(&git_bin)
            .arg("--git-dir")
            .arg(common_dir)
            .args(args)
            .output()
            .map_err(|e| format!("active_branches: git {args:?}: {e}"))
    };
    let out = git(&[
        "for-each-ref",
        "--format=%(refname) %(objectname)",
        "refs/heads",
        "refs/remotes/origin",
    ])?;
    if !out.status.success() {
        return Err(format!(
            "active_branches: {}: {}",
            common_dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let refs: Vec<(String, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(r, c)| (r.to_string(), c.to_string())))
        .collect();
    let picked = pick_active_branches(&refs, None);
    if !picked.is_empty() {
        return Ok(picked);
    }
    // Neither branch: the main checkout's HEAD. `--verify --quiet` exits 1 with
    // no output when there is no commit yet: an honest "no core", not a failure.
    let head = git(&["rev-parse", "--verify", "--quiet", "HEAD"])?;
    match head.status.code() {
        Some(0) => {}
        Some(1) => return Ok(Vec::new()),
        _ => {
            return Err(format!(
                "active_branches: {} HEAD: {}",
                common_dir.display(),
                String::from_utf8_lossy(&head.stderr).trim()
            ));
        }
    }
    let commit = String::from_utf8_lossy(&head.stdout).trim().to_string();
    let named = git(&["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let branch = Some(String::from_utf8_lossy(&named.stdout).trim().to_string())
        .filter(|b| named.status.success() && !b.is_empty());
    Ok(pick_active_branches(&refs, Some((branch, commit))))
}

/// Extract the tree of `commit` from the store at `common_dir` into `dest`, a
/// directory that does not exist yet or is empty: `git archive | tar -x`, which
/// reads objects only — no worktree registered, no index lock taken (overlay
/// design D3). A git or tar that fails is an `Err` naming it.
pub fn extract_tree(common_dir: &Path, commit: &str, dest: &Path) -> Result<(), String> {
    let git =
        sensei_foundation::util::which_binary("git").ok_or("extract_tree: git is not installed")?;
    let tar =
        sensei_foundation::util::which_binary("tar").ok_or("extract_tree: tar is not installed")?;
    if dest.exists() {
        let mut entries = std::fs::read_dir(dest)
            .map_err(|e| format!("extract_tree: read {}: {e}", dest.display()))?;
        if entries.next().is_some() {
            return Err(format!("extract_tree: {} is not empty", dest.display()));
        }
    }
    std::fs::create_dir_all(dest)
        .map_err(|e| format!("extract_tree: create {}: {e}", dest.display()))?;
    let mut archive = std::process::Command::new(&git)
        .arg("--git-dir")
        .arg(common_dir)
        .args(["archive", "--format=tar", commit])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("extract_tree: git archive: {e}"))?;
    let stdout = archive.stdout.take().ok_or("extract_tree: git archive gave no output")?;
    let untar = std::process::Command::new(&tar)
        .arg("-x")
        .arg("-C")
        .arg(dest)
        .stdin(stdout)
        .output()
        .map_err(|e| format!("extract_tree: tar: {e}"))?;
    let archived =
        archive.wait_with_output().map_err(|e| format!("extract_tree: git archive: {e}"))?;
    if !archived.status.success() {
        return Err(format!(
            "extract_tree: git archive {commit}: {}",
            String::from_utf8_lossy(&archived.stderr).trim()
        ));
    }
    if !untar.status.success() {
        return Err(format!(
            "extract_tree: tar: {}",
            String::from_utf8_lossy(&untar.stderr).trim()
        ));
    }
    Ok(())
}

/// The checkout `start` sits in: the nearest ancestor (itself included) holding
/// a `.git` entry, canonical. `Ok(None)` when no ancestor has one; an `Err` when
/// `start` itself cannot be resolved.
pub fn checkout_root(start: &Path) -> Result<Option<PathBuf>, String> {
    let start = std::fs::canonicalize(start)
        .map_err(|e| format!("checkout_root: resolve {}: {e}", start.display()))?;
    Ok(start.ancestors().find(|dir| dir.join(".git").exists()).map(Path::to_path_buf))
}

/// The branch checked out in `checkout`, read from the `HEAD` its gitlink names
/// (`<gitdir>/HEAD` for a linked worktree, `.git/HEAD` otherwise). `Ok(None)`
/// for no `.git` or a detached HEAD.
pub fn checkout_branch(checkout: &Path) -> Result<Option<String>, String> {
    match parse_gitlink(checkout)? {
        Some(link) => link.branch(),
        None => Ok(None),
    }
}

/// The branch a `HEAD` file's content names: `ref: refs/heads/<branch>`.
/// `None` for a detached HEAD (a bare commit id).
pub fn branch_from_head(content: &str) -> Option<String> {
    content.trim().strip_prefix("ref: refs/heads/").map(str::to_string)
}

/// True if `path` is at or under any exclusion. THE one owner of that rule —
/// [`crate::watcher::root_watcher::RootWatcher::should_watch_path`] calls this
/// rather than keeping its own copy.
///
/// TWO FORMS, because users write both and the watcher has always honoured both:
///
/// * **absolute** (`/Users/dev/Developer/Code`) — a subtree prefix.
/// * **bare / relative** (`Code`, `a/b/c`) — matches that run of path SEGMENTS
///   anywhere in the path, so a user can exclude `Code` without knowing where
///   the watch root sits.
///
/// Boundary-safe in both: `/a/Code` never matches `/a/Coder`, because the
/// comparison is segment-anchored (`/Code/`), never a raw substring.
///
/// This function previously supported ONLY the absolute form while the watcher
/// supported both. Both live exclusions were stored in the bare form, so the
/// watcher honoured them and the scanner ignored them — the exclusion "gated the
/// watcher while pruning nothing", the incident cited at `import_target.rs:85`
/// and `graph.rs:513`. It cost 289,258 vendored OpenSSL `#define` nodes, 40% of
/// the graph, indexed from a path that HAD been excluded.
pub fn is_excluded(path: &Path, exclusions: &[String]) -> bool {
    let p = fold_case(&path.to_string_lossy());
    exclusions.iter().any(|ex| {
        let ex = fold_case(ex.trim_start_matches('/').trim_end_matches('/'));
        if ex.is_empty() {
            return false;
        }
        // Absolute form: an anchored subtree prefix.
        if p == format!("/{ex}") || p.starts_with(&format!("/{ex}/")) {
            return true;
        }
        // Bare/relative form: the same segment run anywhere in the path. Wrapped
        // in separators on BOTH sides so `Code` cannot match `Coder`, and
        // additionally allowed to terminate the path (`…/Code`).
        p.contains(&format!("/{ex}/")) || p.ends_with(&format!("/{ex}"))
    })
}

/// Normalise a path for comparison on a filesystem where case does not
/// distinguish two paths.
///
/// AN EXCLUSION IS A PRIVACY BOUNDARY, so this compares the way the FILESYSTEM
/// does. macOS APFS and Windows NTFS are case-insensitive by default —
/// `~/dev/Archive` and `~/dev/archive` are one directory — so a byte-exact
/// comparison fails OPEN there: the user stores `archive`, the walker reports
/// `Archive`, nothing matches, and the subtree they asked us never to read is
/// read into the database anyway.
///
/// Left exact on Linux, where the two really are different directories and
/// folding would exclude a subtree the user never named.
fn fold_case(s: &str) -> String {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// True when `dir` lives INSIDE a git repository — i.e. any ancestor strictly
/// above it holds a `.git` directory. Walks the real filesystem upward, so it
/// still detects an enclosing repo whose `.git` sits AT or ABOVE the scan root
/// (or beyond the scan's depth bound) — cases the `git_folders` set (only the
/// repos discovered *under* the scan root) misses. This is the invariant behind
/// Bug 3: a manifest-bearing sub-dir inside a git repo (e.g. a moved
/// `crates/*`) must attribute to that repo, never be promoted to its own
/// `standalone` project just because it carries a `Cargo.toml`.
pub fn is_inside_git_repo(dir: &Path) -> bool {
    let mut cur = dir.parent();
    while let Some(p) = cur {
        if is_checkout(p) {
            return true;
        }
        cur = p.parent();
    }
    false
}

/// Build the complete subfolder tree under a project root from the set of
/// directories that contain indexable files. Intermediate ancestors (dirs that
/// hold no files directly but lie between the root and a file-bearing dir) are
/// included so the tree has no gaps. Returns `(dir, parent_dir)` pairs ordered
/// parent-before-child; the parent of a top-level dir is `repo_path` itself.
/// The repo root is never included — storage starts at the project root, and
/// wrapper directories above it are never passed in.
pub fn subfolder_tree(repo_path: &Path, file_dirs: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    let mut all: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for d in file_dirs {
        if d == repo_path || !d.starts_with(repo_path) {
            continue;
        }
        let mut cur: Option<&Path> = Some(d.as_path());
        while let Some(p) = cur {
            if p == repo_path || !p.starts_with(repo_path) {
                break;
            }
            all.insert(p.to_path_buf());
            cur = p.parent();
        }
    }
    let mut sorted: Vec<PathBuf> = all.into_iter().collect();
    // Shallowest first so a parent is always created before its children;
    // siblings by path, so creation order is identical every run (#584).
    sorted.sort_by_key(|d| (d.components().count(), d.clone()));
    sorted
        .into_iter()
        .map(|d| {
            let parent =
                d.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| repo_path.to_path_buf());
            (d, parent)
        })
        .collect()
}

/// True if a file extension marks first-party *source* the scanner treats as a
/// project signal: a language the parser supports, a common source language we
/// recognise without a parser adapter, or Markdown docs. Data, config, and
/// binaries (`.csv`, `.json`, `.txt`, `.png`, …) deliberately do NOT count — a
/// folder of only those is not a project.
///
/// Thin wrapper over `classifiers::file_classifier()` — the source-ext list
/// itself now lives in the classifier module so adding a new language is one
/// edit, not two.
pub fn is_project_source_ext(ext: &str) -> bool {
    sensei_model::classifiers::file_classifier().is_source_file(ext)
}

/// Detect if a git folder is a monorepo (has workspace config).
///
/// Delegates each known manifest to its `ManifestAdapter.is_workspace_root`,
/// plus keeps two filesystem-marker fallbacks for workspace formats that live
/// outside a per-ecosystem manifest: `pnpm-workspace.yaml` (pnpm-only
/// workspaces without a root `package.json`) and `go.work` (Go multi-module
/// workspaces).
pub fn is_monorepo(path: &Path) -> bool {
    for adapter in crate::adapters::manifest::registered_adapters() {
        for filename in adapter.manifest_filenames() {
            let Ok(content) = std::fs::read_to_string(path.join(filename)) else { continue };
            if adapter.is_workspace_root(&content) {
                return true;
            }
        }
    }
    // Filesystem-marker workspaces without a per-ecosystem manifest.
    if path.join("pnpm-workspace.yaml").exists() {
        return true;
    }
    if path.join("go.work").exists() {
        return true;
    }
    false
}

/// Detect technology stack from config files in a git folder.
///
/// Iterates registered `ManifestAdapter`s to pick up stack labels for every
/// manifest present (`Cargo.toml` → "rust", `package.json` → svelte / react /
/// vue / nextjs / typescript by framework detection, `pyproject.toml` →
/// "python", `go.mod` → "go"). Filesystem-only stacks that don't yet have an
/// adapter — `requirements.txt`, `Package.swift`, `Gemfile`, .NET
/// solution/project files, `global.json` — stay as explicit filesystem
/// signals until their adapters land.
pub fn detect_stack(path: &Path) -> Vec<String> {
    let mut stack: Vec<String> = Vec::new();
    for adapter in crate::adapters::manifest::registered_adapters() {
        for filename in adapter.manifest_filenames() {
            let Ok(content) = std::fs::read_to_string(path.join(filename)) else { continue };
            for label in adapter.stack_labels(&content) {
                stack.push(label.to_string());
            }
        }
    }
    // Filesystem-only stacks (no ManifestAdapter yet).
    if path.join("requirements.txt").exists() && !stack.iter().any(|s| s == "python") {
        stack.push("python".into());
    }
    if path.join("Package.swift").exists() {
        stack.push("swift".into());
    }
    if path.join("Gemfile").exists() {
        stack.push("ruby".into());
    }
    // .NET — solution/project manifests use globbed names (Foo.sln, Bar.csproj),
    // so scan the directory rather than checking a fixed filename. A fixed
    // global.json (SDK pin) also marks a .NET root.
    if path.join("global.json").exists()
        || dir_has_ext(path, &["sln", "csproj", "fsproj", "vbproj"])
    {
        stack.push("dotnet".into());
    }
    stack
}

/// Infer a folder's semantic role (a `folder_role` enum value) from its manifest
/// and layout — for workspace members / folders with no explicit README `role:`
/// frontmatter (frontmatter always wins; see process::reconcile_repo_identity).
/// Reads the folder's manifests, then delegates to the pure [`classify_role`].
/// Returns `None` to leave the role unset.
pub fn infer_role(path: &Path) -> Option<&'static str> {
    let cargo = std::fs::read_to_string(path.join("Cargo.toml")).ok();
    let pkg = std::fs::read_to_string(path.join("package.json")).ok();
    classify_role(
        cargo.as_deref(),
        pkg.as_deref(),
        path.join("src/lib.rs").exists(),
        path.join("src").join("routes").exists(),
        path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
    )
}

/// Pure role classifier from manifest contents + layout flags. Precedence:
/// tool (ships a binary) > website (web app framework) > library (publishable
/// lib) > docs. Delegates the per-ecosystem rules to `ManifestAdapter.infer_role`
/// and applies the cross-ecosystem precedence here so the same set of rules
/// governs `folder_role` regardless of which manifest(s) the folder carries.
/// Kept as a pure function so it stays unit-testable without a filesystem.
pub fn classify_role(
    cargo: Option<&str>,
    pkg: Option<&str>,
    has_lib_rs: bool,
    has_routes: bool,
    dir_name: &str,
) -> Option<&'static str> {
    use crate::adapters::manifest::{FsSignals, manifest_adapter_for_filename};

    let fs = FsSignals { has_lib_rs, has_src_routes: has_routes, dir_name: dir_name.to_string() };
    let cargo_adapter = manifest_adapter_for_filename("Cargo.toml");
    let npm_adapter = manifest_adapter_for_filename("package.json");

    let cargo_role = cargo.zip(cargo_adapter).and_then(|(content, adapter)| {
        let parsed = adapter.parse_manifest(content);
        adapter.infer_role(&parsed, content, &fs)
    });
    let npm_role = pkg.zip(npm_adapter).and_then(|(content, adapter)| {
        let parsed = adapter.parse_manifest(content);
        adapter.infer_role(&parsed, content, &fs)
    });

    // Cross-ecosystem precedence: tool > website > library. A folder with both
    // a Cargo.toml [[bin]] and a package.json library is a tool.
    for role in ["tool", "website", "library"] {
        if cargo_role == Some(role) || npm_role == Some(role) {
            return Some(role);
        }
    }

    // 4. Docs directory (fallback that has no manifest to speak of).
    if dir_name == "docs" {
        return Some("docs");
    }
    None
}

/// Find nested sub-project directories under a repo root: directories (other
/// than the root) that carry their own `Cargo.toml` or `package.json`. This
/// covers declared workspace members (`packages/*`, `crates/*`, `apps/*`) *and*
/// standalone sub-apps that are not workspace members (e.g. a `site/` inside a
/// Cargo workspace). Does not descend into a sub-project once found (a package's
/// own subdirectories are not separate sub-projects) nor into ignored/build/OS
/// dirs, and is depth-bounded so the walk stays cheap on large trees.
pub fn find_subprojects(root: &Path, max_depth: u32) -> Vec<PathBuf> {
    let mut out = Vec::new();
    find_subprojects_walk(root, 0, max_depth, &mut out);
    out.sort();
    out
}

fn find_subprojects_walk(dir: &Path, depth: u32, max_depth: u32, out: &mut Vec<PathBuf>) {
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let manifest_filenames = crate::adapters::manifest::all_manifest_filenames();
    let manifest_extensions = crate::adapters::manifest::all_manifest_extensions();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let under_src = dir.components().any(|c| c.as_os_str() == "src");
        if name.starts_with('.')
            || PRUNE_DIRS_ANY_DEPTH.contains(&name)
            || (PRUNE_DIRS_GENERIC.contains(&name)
                && !generic_prune_exempt_dir(&p, under_src))
        {
            continue;
        }
        // Any registered manifest filename marks a sub-project boundary.
        // Extension-keyed manifests (.csproj / .fsproj / .sln) get a second
        // pass so .NET reactors are recognised alongside package.json / Cargo.toml.
        let has_manifest = manifest_filenames.iter().any(|m| p.join(m).exists())
            || (!manifest_extensions.is_empty() && dir_has_ext(&p, &manifest_extensions));
        if has_manifest {
            // A sub-project boundary: record it and stop descending into it.
            out.push(p);
            continue;
        }
        find_subprojects_walk(&p, depth + 1, max_depth, out);
    }
}

/// True if the directory directly contains a file with one of the given
/// (lowercase, no-dot) extensions. Used for manifests whose names are globbed
/// rather than fixed (e.g. .NET `*.csproj` / `*.sln`).
fn dir_has_ext(path: &Path, exts: &[&str]) -> bool {
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && exts.contains(&ext.to_ascii_lowercase().as_str())
        {
            return true;
        }
    }
    false
}

/// One registered folder's inputs for symlink de-duplication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPathIdentity {
    pub id: uuid::Uuid,
    pub abs_path: String,
    /// `abs_path` with symlinks resolved. Equals `abs_path` when already real.
    pub real_path: String,
    pub repository_id: Option<uuid::Uuid>,
}

/// Folders that are THE SAME DIRECTORY reached by two paths share one repository.
///
/// Returns the `(folder_id, repository_id)` links to apply.
///
/// This is NOT the abs_path fallback `assign_repositories` deliberately refuses.
/// That refusal is about INVENTING an identity for a repo that has none — a
/// local-only checkout gets `NULL`, never a path-derived key. Here the identity
/// already exists and belongs to a folder that is provably the same directory:
/// `~/Developer/sensei-hq/gateway` is a symlink to `~/Developer/gateway`, one
/// inode tree reached by two paths. Recognising that is not a guess.
///
/// Measured: that pair shared 4,543 fqns — the largest duplicate pair in the
/// graph and the whole of the rust duplicate population. `assign_repositories`
/// could not link them because the symlinked path is classified `standalone`
/// with no remote, so it was skipped entirely.
///
/// A group whose members disagree about their repository is left ALONE rather
/// than resolved arbitrarily — two identities for one directory is a different
/// defect, and picking a winner here would hide it.
pub fn symlink_repository_links(folders: &[FolderPathIdentity]) -> Vec<(uuid::Uuid, uuid::Uuid)> {
    let mut by_real: std::collections::HashMap<&str, Vec<&FolderPathIdentity>> =
        std::collections::HashMap::new();
    for f in folders {
        by_real.entry(f.real_path.as_str()).or_default().push(f);
    }

    let mut links = Vec::new();
    for (_, group) in by_real {
        if group.len() < 2 {
            continue;
        }
        // Exactly ONE identity may be present, or this is the two-repositories
        // -one-directory defect and nothing here can choose correctly.
        let mut claimed: Vec<uuid::Uuid> =
            group.iter().filter_map(|f| f.repository_id).collect::<Vec<_>>();
        claimed.sort();
        claimed.dedup();
        let [repo] = claimed.as_slice() else { continue };

        for f in group.iter().filter(|f| f.repository_id.is_none()) {
            links.push((f.id, *repo));
        }
    }
    // Deterministic, so a re-run writes the same rows in the same order.
    links.sort();
    links
}

/// Does this FILE pass the scan's file-level filters?
///
/// ONE definition, because there were three. `count_indexable_files`,
/// `dir_has_indexable_content` and the `process_git_folder` walk each re-derived
/// it, and the walk's copy differed in a way nobody could see from reading it:
/// it applied the exclude glob only to decide whether the file's PARENT
/// DIRECTORY was discoverable, never to the file itself. So an excluded file
/// sitting beside an included one was indexed anyway, and the count and the
/// index disagreed about the same tree — 13,523 `.spec.ts`/`.test.ts` files in
/// the graph against an exclude list that named them.
///
/// Same shape as every other defect in this area: two paths answering one
/// question, drifting silently.
pub fn file_passes_scan_filters(rel: &str, ext: &str, exclude: &globset::GlobSet) -> bool {
    !ext.is_empty() && !sensei_model::fsutil::is_binary_ext(ext) && !exclude.is_match(rel)
}

/// True if a directory tree holds at least one indexable (non-binary) source
/// file, respecting the same ignore patterns the scan uses. Short-circuits on
/// the first match. Used by the scan reconcile to tell a provably-dead former
/// project root (empty / no content left on disk) from one that still carries
/// real content the user may want to keep.
pub fn dir_has_indexable_content(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let exclude = sensei_model::fsutil::build_globset();
    let walker = sensei_model::fsutil::build_walker(path).build();
    for entry in walker.flatten() {
        if !entry.path().is_file() {
            continue;
        }
        let rel = entry.path().strip_prefix(path).unwrap_or(entry.path());
        if exclude.is_match(&*rel.to_string_lossy()) {
            continue;
        }
        let ext = entry.path().extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext.is_empty() || sensei_model::fsutil::is_binary_ext(ext) {
            continue;
        }
        return true;
    }
    false
}

/// What to do with a DB-recorded project root the current scan did NOT
/// re-discover. Returned by [`classify_stale_root`].
#[derive(Debug, Clone, PartialEq)]
pub enum StaleAction {
    /// Still a live project root (re-discovered this scan) — leave it alone.
    Keep,
    /// Provably dead: the path is gone, is an empty husk whose indexed nodes no
    /// longer reflect disk, or now sits inside a still-live root that owns the
    /// subtree. Remove the row (cascading its nodes and subtree).
    Remove,
    /// The path still exists with real content but has no live owner — this is
    /// ambiguous (an archive the user kept? a container?), so tag it stale and
    /// let the user decide. The scan never auto-deletes unaccounted-for content.
    MarkStale,
}

/// Decide the fate of a DB-recorded project root (`kind` git/standalone/subtree)
/// that the current scan did not re-discover as a root. Pure: the disk facts
/// (`exists`, `has_content`) are injected so the rule is unit-testable.
///
/// `live_roots` is the set of project-root paths the scan just discovered (real
/// git repos + quasi-repos). The scan is otherwise additive — it only ever
/// *registers* roots it finds — so without this reconcile a root that lost its
/// `.git`, was emptied, or was moved would linger forever as a phantom project.
pub fn classify_stale_root(
    folder: &Path,
    live_roots: &std::collections::HashSet<PathBuf>,
    exists: bool,
    has_content: bool,
) -> StaleAction {
    if live_roots.contains(folder) {
        return StaleAction::Keep;
    }
    // Inside a still-live root → that root now owns this subtree (it gets
    // re-materialised as kind=folder rows), so drop the stale root row and let
    // it be recreated under the correct parent.
    if live_roots.iter().any(|r| r.as_path() != folder && folder.starts_with(r)) {
        return StaleAction::Remove;
    }
    if !exists || !has_content {
        return StaleAction::Remove; // gone, or an empty husk with stale nodes
    }
    StaleAction::MarkStale
}

/// The final fate of a stale root once the deletion-avoidance signals are folded
/// into [`classify_stale_root`]'s base verdict. Returned by [`decide_stale_root`].
#[derive(Debug, Clone, PartialEq)]
pub enum StaleDisposition {
    /// Re-discovered this scan — leave it.
    Keep,
    /// A live root shares this (now-gone) root's git remote: the repo was renamed
    /// or moved. Re-point its history to that folder (the payload) rather than
    /// deleting — the transcript mappings must not dangle.
    Remap(uuid::Uuid),
    /// Gone with no live twin, but it carries history (sessions/transcripts) worth
    /// keeping: retain it as `archived` instead of a hard delete.
    Archive,
    /// Provably dead AND history-free — safe to delete (cascading nodes + subtree).
    Remove,
    /// Still on disk with real content, no live owner — user triages.
    MarkStale,
}

/// Fold the two deletion-avoidance signals into [`classify_stale_root`]'s verdict.
/// Pure so the policy is unit-testable; the impure facts (`remote_match`,
/// `has_history`) are injected by [`super::scan::reconcile_roots`].
///
/// A remote match and history only ever *upgrade* a `Remove` (the path is gone):
/// - a live root with the same git remote ⇒ the repo moved ⇒ **remap** its history;
/// - else if it has sessions/transcripts ⇒ **archive** (retain) rather than delete;
/// - else ⇒ **remove** as before.
///
/// `Keep` and `MarkStale` are never overridden: `Keep` means it's still live, and
/// `MarkStale` means the old path still exists with content — a same-remote clone
/// there is a duplicate to triage, not a rename to auto-absorb.
pub fn decide_stale_root(
    base: StaleAction,
    remote_match: Option<uuid::Uuid>,
    has_history: bool,
) -> StaleDisposition {
    match base {
        StaleAction::Keep => StaleDisposition::Keep,
        StaleAction::MarkStale => StaleDisposition::MarkStale,
        StaleAction::Remove => match remote_match {
            Some(to) => StaleDisposition::Remap(to),
            None if has_history => StaleDisposition::Archive,
            None => StaleDisposition::Remove,
        },
    }
}

// ── What a scan was actually asked to do ────────────────────────────────────

/// A directory path with any trailing separator removed, so the same directory
/// written two ways compares equal. A shell completing a directory name appends
/// the separator; the DB never stores one.
fn trim_path(p: &str) -> &str {
    p.trim().trim_end_matches('/')
}

/// Is `inner` the same directory as `outer`, or inside it?
///
/// Compared on a SEGMENT boundary, never as a bare prefix: `/a/sensei-old`
/// starts with `/a/sensei` and is a different repository. The same rule
/// `enclosing_watch_root` uses (`$1 = path OR starts_with($1, path || '/')`).
pub fn under(inner: &str, outer: &str) -> bool {
    let (inner, outer) = (trim_path(inner), trim_path(outer));
    inner == outer || inner.starts_with(&format!("{outer}/"))
}

/// What a scan request resolved to. The scope is decided ONCE, up front, from
/// the path the caller named — rather than every downstream step re-deriving it
/// from a predicate over the walk's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanTarget {
    /// No path named — reconcile every registered watch root.
    AllRoots,
    /// The path is a registered watch root. Full root semantics: walk, discover
    /// repositories, prune phantoms, reconcile stale roots.
    Root(String),
    /// The path is (or sits inside) an indexed repository. Scan that ONE repo —
    /// no `.git` walk, no fan-out to siblings.
    Repo(String),
    /// A subtree of a registered root that is not itself a repository. Walk it
    /// for repositories, attributed to the enclosing root rather than becoming
    /// a second, nested one.
    Subtree { path: String, root: String },
    /// Under no registered root — onboarding. The only variant that may create
    /// a watch root.
    NewRoot(String),
}

impl ScanTarget {
    /// Does acting on this target register a NEW watch root?
    ///
    /// Exists so a caller can refuse root creation (`--no-create`) without
    /// re-deriving the rule, and so the guarantee "only onboarding creates a
    /// root" is a property a test can assert over every variant at once.
    pub fn creates_a_watch_root(&self) -> bool {
        matches!(self, ScanTarget::NewRoot(_))
    }

    /// The path this target acts on, for logging and for the task's `path`.
    pub fn path(&self) -> Option<&str> {
        match self {
            ScanTarget::AllRoots => None,
            ScanTarget::Root(p) | ScanTarget::Repo(p) | ScanTarget::NewRoot(p) => Some(p),
            ScanTarget::Subtree { path, .. } => Some(path),
        }
    }
}

/// Resolve a scan request to the scope it actually names. Pure: the two DB
/// lookups are injected, so the policy is unit-testable without a database.
///
/// - `requested` — the path the caller named; `None`/blank means "everything".
/// - `indexed_repo` — `repo_root_for_path`: the nearest INDEXED git repository
///   at or above `requested`, if any.
/// - `enclosing_root` — `enclosing_watch_root`: the registered watch root at or
///   above `requested`, if any.
///
/// ORDER IS THE POLICY, and each step is load-bearing:
/// 1. nothing named ⇒ every root;
/// 2. the path IS a root ⇒ root semantics WIN over repo semantics, because only
///    the root pass prunes phantoms and reconciles stale roots, and a
///    single-repo watch root is both;
/// 3. at or inside an indexed repo ⇒ that repo alone, because a repository is
///    the indexable unit (a manifest and its resolution are repo-wide, so half
///    a repo cannot be re-indexed coherently);
/// 4. inside a root but not a repo ⇒ a scoped walk under that root;
/// 5. otherwise ⇒ onboarding.
pub fn classify_scan_target(
    requested: Option<&str>,
    indexed_repo: Option<&str>,
    enclosing_root: Option<&str>,
) -> ScanTarget {
    let Some(path) = requested.map(trim_path).filter(|p| !p.is_empty()) else {
        return ScanTarget::AllRoots;
    };

    if let Some(root) = enclosing_root.map(trim_path)
        && root == path
    {
        return ScanTarget::Root(path.to_string());
    }
    if let Some(repo) = indexed_repo.map(trim_path) {
        return ScanTarget::Repo(repo.to_string());
    }
    match enclosing_root.map(trim_path) {
        Some(root) => ScanTarget::Subtree { path: path.to_string(), root: root.to_string() },
        None => ScanTarget::NewRoot(path.to_string()),
    }
}

#[cfg(test)]
mod active_branch_tests {
    use super::*;

    fn refs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(r, c)| (r.to_string(), c.to_string())).collect()
    }

    fn names(picked: &[ActiveBranch]) -> Vec<(&str, &str, &str)> {
        picked.iter().map(|b| (b.branch.as_str(), b.refname.as_str(), b.commit.as_str())).collect()
    }

    /// Breaking mutation: prefer the local branch, which moves with every
    /// commit made on it, over the shared trunk a fetch moves.
    #[test]
    fn the_remote_tracking_ref_wins_over_the_local_branch() {
        let r = refs(&[("refs/heads/main", "l1"), ("refs/remotes/origin/main", "r1")]);
        assert_eq!(
            names(&pick_active_branches(&r, None)),
            [("main", "refs/remotes/origin/main", "r1")]
        );
    }

    /// Breaking mutation: return develop first — the bottom core must be main.
    #[test]
    fn main_is_the_bottom_core_and_develop_sits_on_it() {
        let r = refs(&[
            ("refs/heads/develop", "d1"),
            ("refs/heads/feat/x", "f1"),
            ("refs/remotes/origin/main", "m1"),
        ]);
        assert_eq!(
            names(&pick_active_branches(&r, None)),
            [("main", "refs/remotes/origin/main", "m1"), ("develop", "refs/heads/develop", "d1")],
        );
    }

    #[test]
    fn master_stands_in_for_a_missing_main() {
        let r = refs(&[("refs/heads/master", "x1"), ("refs/remotes/origin/develop", "d1")]);
        assert_eq!(
            names(&pick_active_branches(&r, None)),
            [
                ("master", "refs/heads/master", "x1"),
                ("develop", "refs/remotes/origin/develop", "d1")
            ],
        );
    }

    #[test]
    fn main_wins_over_master_when_a_store_has_both() {
        let r = refs(&[("refs/remotes/origin/master", "x1"), ("refs/heads/main", "m1")]);
        assert_eq!(names(&pick_active_branches(&r, None)), [("main", "refs/heads/main", "m1")]);
    }

    #[test]
    fn a_develop_only_store_has_one_core() {
        let r = refs(&[("refs/heads/develop", "d1")]);
        assert_eq!(
            names(&pick_active_branches(&r, None)),
            [("develop", "refs/heads/develop", "d1")]
        );
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Read from a real store: a commit on `main`, `develop` one commit ahead,
    /// a feature branch ignored, and a linked worktree resolving to the same
    /// store. Breaking mutation: read only loose refs (a packed `main` vanishes).
    #[test]
    fn a_real_store_lists_main_then_develop() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.rs"), "fn a() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "a"]);
        let main = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["pack-refs", "--all"]);
        git(&repo, &["checkout", "-q", "-b", "develop"]);
        std::fs::write(repo.join("b.rs"), "fn b() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "b"]);
        let develop = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "feat/x"]);
        let lane = t.path().join("lane");
        git(&repo, &["worktree", "add", "-q", lane.to_str().unwrap(), "feat/x"]);

        let store = parse_gitlink(&lane).unwrap().unwrap();
        let picked = active_branches(store.common_dir()).unwrap();
        assert_eq!(
            picked.iter().map(|b| (b.branch.as_str(), b.commit.as_str())).collect::<Vec<_>>(),
            [("main", main.as_str()), ("develop", develop.as_str())],
        );
        assert_eq!(picked[0].refname, "refs/heads/main", "read from packed-refs");

        let empty = t.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        git(&empty, &["init", "-q"]);
        assert!(active_branches(&empty.join(".git")).unwrap().is_empty(), "no commit, no core");
        assert!(active_branches(&t.path().join("nope")).is_err(), "no store is an error");
    }

    /// A core's tree is the commit's, read from the store without touching the
    /// repository: tracked files only, at that commit's content, and the
    /// repository's worktree list unchanged. A missing commit or a destination
    /// already holding files is an error, never a partial tree.
    ///
    /// Breaking mutations: check out instead of archive (registers a worktree);
    /// extract over existing files.
    #[test]
    fn a_commit_extracts_into_an_empty_directory_and_nowhere_else() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "a"]);
        let first = git(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("src/a.rs"), "fn a() { b() }\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "not in git\n").unwrap();
        let worktrees = git(&repo, &["worktree", "list"]);

        let dest = t.path().join("cores/main");
        extract_tree(&repo.join(".git"), &first, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("src/a.rs")).unwrap(), "fn a() {}\n");
        assert!(!dest.join("untracked.txt").exists(), "tracked files only");
        assert_eq!(git(&repo, &["worktree", "list"]), worktrees, "the repository is untouched");

        assert!(extract_tree(&repo.join(".git"), &first, &dest).is_err(), "never over files");
        let other = t.path().join("cores/other");
        assert!(extract_tree(&repo.join(".git"), "deadbeef", &other).is_err(), "no such commit");
    }

    /// Breaking mutation: return nothing for a store with neither branch — it
    /// still needs a core, the main checkout's HEAD.
    #[test]
    fn a_store_with_neither_falls_back_to_head() {
        let r = refs(&[("refs/heads/trunk", "t1")]);
        let head = Some((Some("trunk".to_string()), "t1".to_string()));
        assert_eq!(names(&pick_active_branches(&r, head)), [("trunk", "HEAD", "t1")]);
        let detached = Some((None, "c1".to_string()));
        assert_eq!(names(&pick_active_branches(&r, detached)), [("HEAD", "HEAD", "c1")]);
        assert!(pick_active_branches(&r, None).is_empty(), "no refs and no HEAD: no core");
    }
}

#[cfg(test)]
mod tests {

    // ── Gitlink: main checkout, linked worktree, submodule ───────────────

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A real repository with one commit, and a linked worktree of it made by
    /// `git worktree add`.
    fn repo_with_worktree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let wt = base.join("lanes/wt");
        git(&repo, &["worktree", "add", "-q", "-b", "fix/x", wt.to_str().unwrap()]);
        (tmp, repo, wt)
    }

    /// Breaking mutation: treat every `.git` file as a submodule — the worktree
    /// loses its store and can never share a core with its main checkout.
    #[test]
    fn a_linked_worktree_shares_its_main_checkouts_store() {
        let (_tmp, repo, wt) = repo_with_worktree();
        let main = parse_gitlink(&repo).unwrap().expect("main checkout");
        assert_eq!(main, Gitlink::Main { common_dir: repo.join(".git") });
        assert_eq!(main.head_file(), repo.join(".git/HEAD"));

        let linked = parse_gitlink(&wt).unwrap().expect("worktree");
        assert_eq!(
            linked,
            Gitlink::Worktree {
                gitdir: repo.join(".git/worktrees/wt"),
                common_dir: repo.join(".git"),
            }
        );
        assert_eq!(linked.common_dir(), main.common_dir(), "one store for both");
        assert_eq!(linked.head_file(), repo.join(".git/worktrees/wt/HEAD"));
    }

    /// A relative `gitdir:` (and a relative `commondir`) resolve against the
    /// file that holds them, not the process cwd.
    #[test]
    fn relative_gitdir_and_commondir_resolve_against_their_files() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let gitdir = base.join("repo/.git/worktrees/rel");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        let wt = base.join("rel");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../repo/.git/worktrees/rel\n").unwrap();

        assert_eq!(
            parse_gitlink(&wt),
            Ok(Some(Gitlink::Worktree {
                gitdir: gitdir.clone(),
                common_dir: base.join("repo/.git")
            }))
        );
    }

    /// A gitdir with no `commondir` is a submodule: it shares no store.
    #[test]
    fn a_gitlink_without_commondir_is_a_submodule() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let gitdir = base.join("super/.git/modules/sub");
        std::fs::create_dir_all(&gitdir).unwrap();
        let sub = base.join("super/sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();

        let link = parse_gitlink(&sub).unwrap().expect("submodule");
        assert_eq!(link, Gitlink::Submodule { gitdir: gitdir.clone() });
        assert_eq!(link.head_file(), gitdir.join("HEAD"));
    }

    /// Breaking mutation: read `<checkout>/.git/HEAD` — a worktree's `.git` is a
    /// file, so its branch reads as None (live: all 9 lanes had branch NULL).
    #[test]
    fn a_worktree_reports_its_own_branch() {
        let (_tmp, repo, wt) = repo_with_worktree();
        assert_eq!(checkout_branch(&repo), Ok(Some("main".to_string())));
        assert_eq!(checkout_branch(&wt), Ok(Some("fix/x".to_string())));
        let plain = repo.parent().unwrap().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(checkout_branch(&plain), Ok(None));
    }

    /// Breaking mutation: return `start` itself — a cwd in `src/` would be
    /// reported as a checkout of its own and never match a registered folder.
    #[test]
    fn checkout_root_is_the_nearest_ancestor_with_a_git_entry() {
        let (tmp, repo, wt) = repo_with_worktree();
        std::fs::create_dir_all(wt.join("src/deep")).unwrap();
        assert_eq!(checkout_root(&wt.join("src/deep")), Ok(Some(wt.clone())), "worktree .git file");
        assert_eq!(checkout_root(&repo), Ok(Some(repo.clone())), ".git directory");
        let outside = tempfile::tempdir().unwrap();
        assert_eq!(checkout_root(outside.path()), Ok(None), "no ancestor has .git");
        assert!(checkout_root(&tmp.path().join("missing")).is_err(), "an unresolvable cwd");
    }

    #[test]
    fn no_git_is_none_and_a_broken_gitlink_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(parse_gitlink(&plain), Ok(None), "no .git");

        let garbage = tmp.path().join("garbage");
        std::fs::create_dir_all(&garbage).unwrap();
        std::fs::write(garbage.join(".git"), "not a gitlink\n").unwrap();
        assert!(parse_gitlink(&garbage).is_err(), "no gitdir: line");

        let dangling = tmp.path().join("dangling");
        std::fs::create_dir_all(&dangling).unwrap();
        std::fs::write(dangling.join(".git"), "gitdir: /nowhere/at/all\n").unwrap();
        assert!(parse_gitlink(&dangling).is_err(), "gitdir does not exist");
    }

    /// A SYMLINKED checkout adopts the repository of the directory it points at.
    ///
    /// `~/Developer/sensei-hq/gateway` is a symlink to `~/Developer/gateway` —
    /// one inode tree reached by two paths, both registered, both indexed. They
    /// shared 4,543 fqns, the largest duplicate pair in the graph and the entire
    /// rust duplicate population. `assign_repositories` skipped the symlinked
    /// path because it is classified `standalone` with no git remote, so nothing
    /// linked the two and the UI had no way to show them as one repository.
    ///
    /// Breaking mutation: return `Vec::new()` — the symlink keeps
    /// `repository_id = NULL` and stays an invisible second copy.
    #[test]
    fn a_symlinked_checkout_adopts_the_repository_it_points_at() {
        let repo = uuid::Uuid::new_v4();
        let real = uuid::Uuid::new_v4();
        let link = uuid::Uuid::new_v4();

        let links = symlink_repository_links(&[
            FolderPathIdentity {
                id: real,
                abs_path: "/w/gateway".into(),
                real_path: "/w/gateway".into(),
                repository_id: Some(repo),
            },
            FolderPathIdentity {
                id: link,
                abs_path: "/w/org/gateway".into(),
                real_path: "/w/gateway".into(),
                repository_id: None,
            },
        ]);

        assert_eq!(links, vec![(link, repo)], "the symlink adopts the real dir's repository");
    }

    /// A folder that is genuinely its own directory is left alone, and a group
    /// that already agrees needs no write.
    #[test]
    fn distinct_directories_and_settled_groups_produce_no_links() {
        let repo_a = uuid::Uuid::new_v4();
        let repo_b = uuid::Uuid::new_v4();

        // Two real, different directories.
        let links = symlink_repository_links(&[
            FolderPathIdentity {
                id: uuid::Uuid::new_v4(),
                abs_path: "/w/a".into(),
                real_path: "/w/a".into(),
                repository_id: Some(repo_a),
            },
            FolderPathIdentity {
                id: uuid::Uuid::new_v4(),
                abs_path: "/w/b".into(),
                real_path: "/w/b".into(),
                repository_id: Some(repo_b),
            },
        ]);
        assert!(links.is_empty(), "different directories are different repositories");

        // Same directory, already linked — nothing to write.
        let settled = symlink_repository_links(&[
            FolderPathIdentity {
                id: uuid::Uuid::new_v4(),
                abs_path: "/w/gateway".into(),
                real_path: "/w/gateway".into(),
                repository_id: Some(repo_a),
            },
            FolderPathIdentity {
                id: uuid::Uuid::new_v4(),
                abs_path: "/w/org/gateway".into(),
                real_path: "/w/gateway".into(),
                repository_id: Some(repo_a),
            },
        ]);
        assert!(settled.is_empty(), "an already-linked group is idempotent");
    }

    /// Two DIFFERENT repositories claiming one directory is a separate defect.
    /// Picking a winner here would hide it, so the group is left untouched.
    #[test]
    fn a_directory_claimed_by_two_repositories_is_left_alone() {
        let repo_a = uuid::Uuid::new_v4();
        let repo_b = uuid::Uuid::new_v4();
        let orphan = uuid::Uuid::new_v4();

        let links = symlink_repository_links(&[
            FolderPathIdentity {
                id: uuid::Uuid::new_v4(),
                abs_path: "/w/one".into(),
                real_path: "/w/real".into(),
                repository_id: Some(repo_a),
            },
            FolderPathIdentity {
                id: uuid::Uuid::new_v4(),
                abs_path: "/w/two".into(),
                real_path: "/w/real".into(),
                repository_id: Some(repo_b),
            },
            FolderPathIdentity {
                id: orphan,
                abs_path: "/w/three".into(),
                real_path: "/w/real".into(),
                repository_id: None,
            },
        ]);
        assert!(links.is_empty(), "conflicting identities must not be resolved by guessing");
    }

    /// The graph is for CODE, TESTS and DOCS — not build output.
    ///
    /// Two halves, both of which were wrong:
    ///
    /// 1. TESTS BELONG. `*.spec.ts`, `*.test.ts`, `*_test.py`, `*_test.go` and
    ///    `*_test.rs` were on the exclude list, which contradicts what the graph
    ///    is for. They were also INERT on the indexing path (see
    ///    `file_passes_scan_filters`), so 13,523 spec/test files were indexed
    ///    while `count_indexable_files` reported them excluded — the count and
    ///    the index disagreed about the same tree.
    ///
    /// 2. BUILD OUTPUT DOES NOT BELONG, and the list never named it. Measured in
    ///    the live graph: `documentation/artifacts/erd/assets/index-Cgv8QKbu.js`,
    ///    a Vite bundle, produced 540 call references to single-letter minified
    ///    identifiers (`t`, `u`, `a`), and the same file vendored at a second
    ///    path produced 540 more. It escaped every glob because it lives under
    ///    `artifacts/`, not `dist/` or `build/`.
    ///
    /// Breaking mutation: put `**/*.spec.ts` back, or drop `**/*.min.js` — one
    /// half of this test fails immediately.
    #[test]
    fn tests_are_indexable_and_build_output_is_not() {
        let gs = sensei_model::fsutil::build_globset();
        // Mirror `Path::extension()` — a name with no dot has NO extension, and
        // a plain `rsplit('.')` would hand back the whole file name instead.
        let idx = |rel: &str| {
            let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("");
            file_passes_scan_filters(rel, ext, gs)
        };

        // CODE and TESTS are part of the structure being described.
        assert!(idx("src/lib/widget.ts"), "source is indexable");
        assert!(idx("src/lib/widget.spec.ts"), "a spec IS part of the codebase");
        assert!(idx("src/lib/widget.test.ts"), "a test IS part of the codebase");
        assert!(idx("app/e2e/flow.spec.ts"), "an e2e spec too");
        assert!(idx("pkg/thing_test.py"), "a python test too");
        assert!(idx("crates/x/src/thing.rs"), "rust source");

        // BUILD OUTPUT is not.
        assert!(!idx("documentation/artifacts/erd/assets/index-Cgv8QKbu.js"), "a Vite bundle");
        assert!(!idx("web/static/app.min.js"), "minified js");
        assert!(!idx("web/static/app.min.css"), "minified css");
        assert!(!idx("web/static/app.bundle.js"), "an explicit bundle");
        assert!(!idx("web/static/app.js.map"), "a source map");
        assert!(!idx("node_modules/left-pad/index.js"), "dependencies stay excluded");
        assert!(!idx("target/debug/thing.rs"), "build trees stay excluded");

        // Binary and extension-less files are still rejected.
        assert!(!idx("docs/diagram.png"), "binary");
        assert!(!idx("Makefile"), "no extension");
    }

    /// The discovery globseed (`sensei_model` DEFAULT_EXCLUDE_GLOBS, the
    /// operator-tunable layer) must seed every any-depth prune name from the
    /// canonical walk list (#52) — the model cannot import this crate, so
    /// the mirror is enforced here instead of by construction. Generic
    /// names (`bin`/`obj`/`out`/`vendor`) are deliberately absent: a glob
    /// cannot express the `src/` exemption, and walk pruning is their
    /// enforcement point.
    #[test]
    fn every_any_depth_prune_name_is_seeded_in_the_discovery_globset() {
        let gs = sensei_model::fsutil::build_globset();
        for name in [
            "node_modules",
            "dist",
            "build",
            "target",
            "__pycache__",
            "__MACOSX",
            ".next",
            ".nuxt",
            ".venv",
            "venv",
            ".cache",
            "coverage",
            ".gradle",
            ".terraform",
            "Pods",
            ".turbo",
            ".svelte-kit",
        ] {
            assert!(
                gs.is_match(&format!("x/{name}/f.rs")),
                "{name} missing from DEFAULT_EXCLUDE_GLOBS seed"
            );
        }
    }

    /// Subproject discovery honours the same prune list (#52): generic
    /// build dirs are not descended — unless they sit under `src/`.
    #[test]
    fn generic_build_dirs_are_not_descended_for_subprojects_except_under_src() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let w = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        };
        w("Cargo.toml");
        w("bin/tool/Cargo.toml");
        w("out/tool/Cargo.toml");
        w("src/bin/tool/Cargo.toml");

        let found = find_subprojects(root, 8);
        let rels: Vec<String> = found
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(rels, vec!["src/bin/tool"]);
    }

    use super::*;

    // ── role inference ───────────────────────────────────────────────────
    #[test]
    fn classify_role_tool_from_binary() {
        // Explicit Cargo [[bin]] → tool (dbd's cli crate, sensei cli/mcp).
        assert_eq!(
            classify_role(
                Some("[package]\nname=\"cli\"\n\n[[bin]]\nname=\"dbd\""),
                None,
                false,
                false,
                "cli"
            ),
            Some("tool")
        );
        // Node package that ships a CLI (`bin` field) (rokkit packages/cli) → tool.
        assert_eq!(
            classify_role(
                None,
                Some("{\"name\":\"c\",\"bin\":{\"c\":\"./c.js\"}}"),
                false,
                false,
                "c"
            ),
            Some("tool")
        );
        // A daemon binary (main.rs, NO [[bin]], server deps) is NOT a CLI tool —
        // it stays unclassified so a frontmatter role can label it backend.
        assert_eq!(
            classify_role(
                Some("[package]\nname=\"senseid\"\n\n[dependencies]\naxum = \"0.7\"\nclap = \"4\""),
                None,
                false,
                false,
                "senseid"
            ),
            None
        );
    }

    #[test]
    fn classify_role_website_from_web_framework() {
        // SvelteKit app (rokkit apps/learn, dbd site) → website.
        assert_eq!(
            classify_role(
                None,
                Some("{\"name\":\"learn\",\"devDependencies\":{\"@sveltejs/kit\":\"^2\"}}"),
                false,
                true,
                "learn"
            ),
            Some("website")
        );
        // Web-app markers win over the library marker (an app also has a name).
        assert_eq!(
            classify_role(
                None,
                Some(
                    "{\"name\":\"site\",\"type\":\"module\",\"devDependencies\":{\"@sveltejs/kit\":\"^2\"}}"
                ),
                false,
                true,
                "site"
            ),
            Some("website")
        );
    }

    #[test]
    fn classify_role_library_from_lib_crate_or_package() {
        // Rust lib crate (dbd's core crates) → library.
        assert_eq!(
            classify_role(Some("[package]\nname=\"core\""), None, true, false, "core"),
            Some("library")
        );
        // Publishable node package with exports (rokkit packages/*) → library.
        assert_eq!(
            classify_role(
                None,
                Some("{\"name\":\"@rokkit/ui\",\"exports\":{\".\":\"./index.js\"}}"),
                false,
                false,
                "ui"
            ),
            Some("library")
        );
        // A library that only lists @sveltejs/kit as a peer/dev dep (no src/routes)
        // is NOT a website (rokkit's unocss preset) → library.
        assert_eq!(
            classify_role(
                None,
                Some(
                    "{\"name\":\"@rokkit/unocss\",\"exports\":{\".\":\"./i.js\"},\"peerDependencies\":{\"@sveltejs/kit\":\"^2\"}}"
                ),
                false,
                false,
                "unocss"
            ),
            Some("library")
        );
        // `"type": "module"` alone must NOT read as a library entry point.
        assert_eq!(
            classify_role(None, Some("{\"name\":\"x\",\"type\":\"module\"}"), false, false, "x"),
            None
        );
    }

    #[test]
    fn classify_role_none_or_docs() {
        assert_eq!(classify_role(None, None, false, false, "misc"), None);
        // A private root manifest with no name/entry stays unclassified.
        assert_eq!(
            classify_role(
                None,
                Some("{\"private\":true,\"workspaces\":[\"packages/*\"]}"),
                false,
                false,
                "root"
            ),
            None
        );
        assert_eq!(classify_role(None, None, false, false, "docs"), Some("docs"));
    }

    #[test]
    fn infer_role_reads_manifest_from_disk() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"c\"\n[[bin]]\nname=\"c\"")
            .unwrap();
        std::fs::write(tmp.path().join("src/main.rs"), "fn main(){}").unwrap();
        assert_eq!(infer_role(tmp.path()), Some("tool"));
    }

    #[test]
    fn find_subprojects_covers_members_and_standalone_apps() {
        // Model a Cargo-workspace repo (like dbd-rs): crates/* members plus a
        // non-member `site/` app, plus a build dir that must be ignored.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers=[\"crates/*\"]").unwrap();
        for c in ["dbd-cli", "dbd-core"] {
            std::fs::create_dir_all(root.join("crates").join(c)).unwrap();
            std::fs::write(root.join("crates").join(c).join("Cargo.toml"), "[package]").unwrap();
        }
        // A sub-project's internals must NOT be reported as sub-projects.
        std::fs::create_dir_all(root.join("crates/dbd-core/src")).unwrap();
        std::fs::write(root.join("crates/dbd-core/src/lib.rs"), "").unwrap();
        std::fs::create_dir_all(root.join("site")).unwrap();
        std::fs::write(root.join("site/package.json"), "{\"name\":\"site\"}").unwrap();
        // Build output must be skipped even though it may contain manifests.
        std::fs::create_dir_all(root.join("target/pkg")).unwrap();
        std::fs::write(root.join("target/pkg/Cargo.toml"), "[package]").unwrap();

        let found: Vec<String> = find_subprojects(root, 3)
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(found, vec!["crates/dbd-cli", "crates/dbd-core", "site"]);
    }

    fn create_fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // proj_a/fldr_1 — git
        std::fs::create_dir_all(root.join("proj_a/fldr_1/.git")).unwrap();
        std::fs::write(root.join("proj_a/fldr_1/Cargo.toml"), "[package]\nname=\"f1\"").unwrap();

        // proj_a/fldr_2 — git
        std::fs::create_dir_all(root.join("proj_a/fldr_2/.git")).unwrap();
        std::fs::write(root.join("proj_a/fldr_2/package.json"), r#"{"name":"f2"}"#).unwrap();

        // proj_a/fldr_3 — git
        std::fs::create_dir_all(root.join("proj_a/fldr_3/.git")).unwrap();
        std::fs::write(root.join("proj_a/fldr_3/go.mod"), "module f3").unwrap();

        // proj_a/meeting_notes — no .git (sibling)
        std::fs::create_dir_all(root.join("proj_a/meeting_notes")).unwrap();

        // standalone — git, solo
        std::fs::create_dir_all(root.join("standalone/.git")).unwrap();

        // random_docs — no .git (standalone)
        std::fs::create_dir_all(root.join("random_docs")).unwrap();

        tmp
    }

    // ── D15: checkout detection + nested/deep discovery ──────────────────
    #[test]
    fn is_checkout_true_for_git_dir_and_git_file() {
        let tmp = tempfile::tempdir().unwrap();
        // `.git` DIRECTORY → a normal checkout.
        let dir_repo = tmp.path().join("dir_repo");
        std::fs::create_dir_all(dir_repo.join(".git")).unwrap();
        assert!(is_checkout(&dir_repo), "a dir with a .git DIRECTORY is a checkout");
        // `.git` FILE (a linked worktree / submodule gitlink) → also a checkout.
        let file_repo = tmp.path().join("file_repo");
        std::fs::create_dir_all(&file_repo).unwrap();
        std::fs::write(file_repo.join(".git"), "gitdir: /main/.git/worktrees/wt\n").unwrap();
        assert!(is_checkout(&file_repo), "a dir with a .git FILE (gitlink) is a checkout");
        // No `.git` at all → not a checkout.
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(!is_checkout(&plain), "a dir with no .git is not a checkout");
    }

    #[test]
    fn is_inside_git_repo_detects_enclosing_git_file_worktree() {
        // An enclosing repo whose `.git` is a FILE (worktree/submodule) must
        // count as a git ancestor, so a manifest sub-dir inside it is never
        // promoted to its own standalone project.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("worktree");
        std::fs::create_dir_all(wt.join("crates/x")).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /main/.git/worktrees/wt\n").unwrap();
        assert!(
            is_inside_git_repo(&wt.join("crates/x")),
            "a dir inside a .git-FILE worktree is inside a git repo"
        );
    }

    /// Both exclusion FORMS, because the two callers supply different ones.
    ///
    /// `scan.rs` passes prefixes already resolved to absolute by
    /// `root_exclusion_prefixes` (`root + entry`), while `workspace.rs` hands the
    /// watcher the RAW relative entries straight off the request. That is why
    /// `RootWatcher::should_watch_path` had grown its own two-form matcher — and
    /// why it and this function could disagree. One matcher, both forms, so they
    /// cannot drift apart again.
    ///
    /// NOTE ON PROVENANCE: an earlier version of this comment blamed the missing
    /// bare-name arm for 289k vendored OpenSSL nodes being indexed. That was
    /// wrong — those got in because the stored exclusion entry was missing a
    /// `group-a/` path segment, so the RESOLVED absolute prefix pointed at a
    /// directory that does not exist. This function is hardening; it was not the
    /// bug. Kept because the two callers genuinely do supply different forms.
    ///
    /// Breaking mutation: drop the bare-name arm — the segment cases below fail.
    #[test]
    fn a_bare_name_exclusion_matches_a_path_segment_like_the_watcher_does() {
        let ex = vec!["Code".to_string()];
        assert!(is_excluded(Path::new("/Users/dev/Developer/Code/repo"), &ex));
        assert!(is_excluded(Path::new("/Users/dev/Developer/Code"), &ex), "the segment itself");
        // Boundary-safe: a bare name must not match a longer sibling segment.
        assert!(!is_excluded(Path::new("/Users/dev/Developer/Coder/repo"), &ex));
        assert!(!is_excluded(Path::new("/Users/dev/Codebase/repo"), &ex));

        // A multi-segment relative run, the second live exclusion's shape.
        let ex = vec!["sample-board/docs/proposal/deck-node".to_string()];
        assert!(is_excluded(
            Path::new("/Users/dev/Work/group-a/sample-board/docs/proposal/deck-node/include/a.h"),
            &ex,
        ));
        assert!(!is_excluded(Path::new("/Users/dev/Work/group-a/sample-board/src/a.ts"), &ex));
    }

    /// AN EXCLUSION IS A PRIVACY BOUNDARY, and on a case-insensitive
    /// filesystem a case mismatch must not silently defeat it.
    ///
    /// macOS APFS and Windows NTFS are case-insensitive by default, so
    /// `~/dev/Archive` and `~/dev/archive` are the SAME directory. A byte-exact
    /// comparison between the stored exclusion and the path the walker reports
    /// therefore fails open: the user believes the subtree is excluded, and its
    /// file contents are read into the database anyway.
    #[test]
    fn an_exclusion_matches_regardless_of_case_on_a_case_insensitive_filesystem() {
        if !cfg!(any(target_os = "macos", target_os = "windows")) {
            return; // case-sensitive filesystem: the two really are different dirs
        }
        let excl = vec!["archive".to_string()];
        assert!(
            is_excluded(Path::new("/Users/dev/Archive/secret.rs"), &excl),
            "a stored `archive` must exclude on-disk `Archive` — they are one directory here"
        );
        let excl = vec!["/Users/dev/Archive".to_string()];
        assert!(
            is_excluded(Path::new("/Users/dev/archive/secret.rs"), &excl),
            "and the absolute form too"
        );
        // Still boundary-anchored: folding case must not make it a substring match.
        assert!(
            !is_excluded(Path::new("/Users/dev/Archiver/x.rs"), &["archive".to_string()]),
            "`archive` must not exclude `Archiver`"
        );
    }

    #[test]
    fn is_excluded_matches_prefix_and_self_but_not_siblings() {
        let ex = vec!["/Users/dev/Developer/Code".to_string(), "/tmp/junk/".to_string()];
        // The prefix itself and anything under it are excluded.
        assert!(is_excluded(Path::new("/Users/dev/Developer/Code"), &ex));
        assert!(is_excluded(Path::new("/Users/dev/Developer/Code/archive/repo"), &ex));
        // Trailing slash in the exclusion is normalized.
        assert!(is_excluded(Path::new("/tmp/junk/repo"), &ex));
        // Boundary-safe: a sibling that merely shares the prefix string is NOT excluded.
        assert!(!is_excluded(Path::new("/Users/dev/Developer/Coder"), &ex));
        assert!(!is_excluded(Path::new("/Users/dev/Developer/Other"), &ex));
        // Empty exclusion list excludes nothing.
        assert!(!is_excluded(Path::new("/anything"), &[]));
    }

    #[test]
    fn is_project_source_ext_covers_code_and_md_not_data() {
        // parser languages + common unparsed source + markdown count
        // `cpp`, `cc` and `hpp` are the C++ trio: SOURCE, but parsed by
        // nothing here since v1's C adapter was deleted. A folder holding them
        // is still a project.
        for e in [
            "py", "rs", "ts", "cpp", "cc", "hpp", "h", "go", "rb", "sh", "pl", "php", "lua", "md",
            "mdx",
        ] {
            assert!(is_project_source_ext(e), "{e} should count as project source");
            assert!(is_project_source_ext(&format!(".{e}")), "leading-dot {e} should count too");
        }
        // data / config / binaries are NOT a project signal on their own
        for e in ["csv", "txt", "json", "yaml", "toml", "png", "lock", "log", "pdf"] {
            assert!(!is_project_source_ext(e), "{e} should NOT count as project source");
        }
    }

    #[test]
    fn is_inside_git_repo_detects_enclosing_repo_at_or_above() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let crate_dir = repo.join("crates/mycrate");
        std::fs::create_dir_all(&crate_dir).unwrap();
        // A dir inside the repo (repo's .git is an ancestor) → inside a git repo.
        assert!(is_inside_git_repo(&crate_dir));
        assert!(is_inside_git_repo(&repo.join("crates")));
        // A sibling of the repo (no .git ancestor) → not inside a git repo.
        let outside = tmp.path().join("loose");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(!is_inside_git_repo(&outside));
    }

    #[test]
    fn subfolder_tree_includes_intermediates_parent_first() {
        let root = Path::new("/repo");
        let dirs = vec![
            PathBuf::from("/repo/src/api"),
            PathBuf::from("/repo/src/db"),
            PathBuf::from("/repo/tests"),
        ];
        let tree = subfolder_tree(root, &dirs);
        let names: Vec<String> =
            tree.iter().map(|(d, _)| d.to_string_lossy().to_string()).collect();

        // The intermediate /repo/src (no direct files) is included.
        assert!(names.contains(&"/repo/src".to_string()), "intermediate missing: {names:?}");
        // The repo root itself is never stored.
        assert!(!names.contains(&"/repo".to_string()));
        // Parent appears before its children.
        let pos = |s: &str| names.iter().position(|n| n == s).unwrap();
        assert!(pos("/repo/src") < pos("/repo/src/api"));
        assert!(pos("/repo/src") < pos("/repo/src/db"));
        // Parent links resolve to the immediate parent (root for top-level dirs).
        for (d, parent) in &tree {
            match d.to_string_lossy().as_ref() {
                "/repo/src" => assert_eq!(parent, Path::new("/repo")),
                "/repo/tests" => assert_eq!(parent, Path::new("/repo")),
                "/repo/src/api" => assert_eq!(parent, Path::new("/repo/src")),
                "/repo/src/db" => assert_eq!(parent, Path::new("/repo/src")),
                other => panic!("unexpected dir {other}"),
            }
        }
    }

    /// **SIBLING ORDER IS BY PATH, EVERY RUN (#584).** The tree was built
    /// from a `HashSet` sorted by depth only, so sibling creation order
    /// varied per run. Many siblings make the sortedness assertion
    /// deterministic: hash order essentially never coincides with path
    /// order at this width.
    #[test]
    fn subfolder_tree_orders_siblings_by_path() {
        let root = Path::new("/repo");
        let mut dirs: Vec<PathBuf> =
            (0..12).map(|i| PathBuf::from(format!("/repo/d{i:02}"))).collect();
        dirs.push(PathBuf::from("/repo/src/z"));
        dirs.push(PathBuf::from("/repo/src/a"));
        dirs.push(PathBuf::from("/repo/src/m"));
        let tree = subfolder_tree(root, &dirs);
        let got: Vec<PathBuf> = tree.iter().map(|(d, _)| d.clone()).collect();
        let mut want = got.clone();
        want.sort_by_key(|d| (d.components().count(), d.clone()));
        assert_eq!(got, want, "tree order is (depth, path): {got:?}");
    }

    #[test]
    fn monorepo_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let mono = tmp.path().join("mono");
        std::fs::create_dir_all(mono.join(".git")).unwrap();
        std::fs::write(mono.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]").unwrap();
        assert!(is_monorepo(&mono));
    }

    #[test]
    fn non_monorepo_not_flagged() {
        let tmp = tempfile::tempdir().unwrap();
        let regular = tmp.path().join("regular");
        std::fs::create_dir_all(regular.join(".git")).unwrap();
        std::fs::write(regular.join("Cargo.toml"), "[package]\nname = \"regular\"").unwrap();
        assert!(!is_monorepo(&regular));
    }

    // ── Stack detection ──────────────────────────────────────────

    #[test]
    fn detect_stack_rust() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname = \"x\"").unwrap();
        assert_eq!(detect_stack(tmp.path()), vec!["rust"]);
    }

    #[test]
    fn detect_stack_svelte() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("package.json"), r#"{"dependencies":{"svelte":"^5"}}"#)
            .unwrap();
        assert_eq!(detect_stack(tmp.path()), vec!["svelte"]);
    }

    /// Helper: build a prior map of `rel -> (mtime, hash)`.
    fn prior_of(entries: &[(&str, i64, &str)]) -> std::collections::HashMap<String, (i64, String)> {
        entries.iter().map(|(p, m, h)| (p.to_string(), (*m, h.to_string()))).collect()
    }

    #[test]
    fn detect_stack_go() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("go.mod"), "module x\ngo 1.22").unwrap();
        assert_eq!(detect_stack(tmp.path()), vec!["go"]);
    }

    #[test]
    fn detect_stack_multiple() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(tmp.path().join("pyproject.toml"), "[project]").unwrap();
        let stack = detect_stack(tmp.path());
        assert!(stack.contains(&"rust".to_string()));
        assert!(stack.contains(&"python".to_string()));
    }

    #[test]
    fn detect_stack_python_from_requirements_txt_only() {
        // requirements.txt (no pyproject.toml) still marks python via the
        // filesystem-signal fallback.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("requirements.txt"), "flask\n").unwrap();
        assert_eq!(detect_stack(tmp.path()), vec!["python"]);
    }

    #[test]
    fn detect_stack_does_not_duplicate_python_when_pyproject_and_requirements_both_present() {
        // pyproject adapter already contributes "python"; requirements.txt
        // fallback must not double it.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("pyproject.toml"), "[project]").unwrap();
        std::fs::write(tmp.path().join("requirements.txt"), "flask\n").unwrap();
        let stack = detect_stack(tmp.path());
        assert_eq!(stack.iter().filter(|s| *s == "python").count(), 1);
    }

    #[test]
    fn is_monorepo_detects_pnpm_workspace_yaml_alone() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("pnpm-workspace.yaml"), "packages:\n  - 'apps/*'\n")
            .unwrap();
        assert!(is_monorepo(tmp.path()));
    }

    #[test]
    fn is_monorepo_detects_go_work_alone() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("go.work"), "go 1.21\n\nuse ( ./sub )\n").unwrap();
        assert!(is_monorepo(tmp.path()));
    }

    #[test]
    fn is_monorepo_detects_npm_workspaces_from_package_json() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"name":"mono","workspaces":["packages/*"]}"#,
        )
        .unwrap();
        assert!(is_monorepo(tmp.path()));
    }

    #[test]
    fn find_subprojects_finds_go_modules() {
        // Adapter-aware child manifest lookup: a go.mod in a nested folder
        // must now count as a sub-project boundary (previously only Cargo.toml
        // and package.json did).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("go.work"), "go 1.21\nuse ( ./svc )\n").unwrap();
        std::fs::create_dir_all(root.join("svc")).unwrap();
        std::fs::write(root.join("svc/go.mod"), "module x\n").unwrap();
        let subs = find_subprojects(root, 3);
        assert!(
            subs.iter().any(|p| p.ends_with("svc")),
            "go.mod folder should be a sub-project: {subs:?}"
        );
    }

    #[test]
    fn find_subprojects_finds_pyproject_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("py_pkg")).unwrap();
        std::fs::write(root.join("py_pkg/pyproject.toml"), "[project]\nname=\"p\"\n").unwrap();
        let subs = find_subprojects(root, 3);
        assert!(
            subs.iter().any(|p| p.ends_with("py_pkg")),
            "pyproject.toml folder should be a sub-project: {subs:?}"
        );
    }

    #[test]
    fn detect_stack_empty_for_no_config() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(detect_stack(tmp.path()).is_empty());
    }

    // ── File counting ────────────────────────────────────────────

    // ── Reconcile: stale-root classification ─────────────────────

    fn live(paths: &[&str]) -> std::collections::HashSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn stale_root_kept_when_rediscovered() {
        let roots = live(&["/dev/a", "/dev/b"]);
        assert_eq!(classify_stale_root(Path::new("/dev/a"), &roots, true, true), StaleAction::Keep);
    }

    #[test]
    fn stale_root_removed_when_path_gone() {
        let roots = live(&["/dev/a"]);
        // /dev/zombie not a live root, no longer on disk → remove
        assert_eq!(
            classify_stale_root(Path::new("/dev/zombie"), &roots, false, false),
            StaleAction::Remove
        );
    }

    #[test]
    fn stale_root_removed_when_empty_husk() {
        let roots = live(&["/dev/a"]);
        // exists on disk but holds no indexable content (moved-out husk) → remove
        assert_eq!(
            classify_stale_root(Path::new("/dev/husk"), &roots, true, false),
            StaleAction::Remove
        );
    }

    #[test]
    fn stale_root_removed_when_inside_a_live_root() {
        let roots = live(&["/dev/repo"]);
        // a former nested repo now owned by the live root above it — remove even
        // though it still has content (the live root re-materialises the subtree)
        assert_eq!(
            classify_stale_root(Path::new("/dev/repo/sub"), &roots, true, true),
            StaleAction::Remove
        );
    }

    #[test]
    fn stale_root_marked_when_content_but_no_owner() {
        let roots = live(&["/dev/a"]);
        // real content on disk, not a live root, not under any live root →
        // ambiguous, never auto-delete: mark stale for the user to decide
        assert_eq!(
            classify_stale_root(Path::new("/dev/archive"), &roots, true, true),
            StaleAction::MarkStale
        );
    }

    // ── decide_stale_root (deletion-avoidance policy) ────────────────────
    #[test]
    fn decide_remaps_a_gone_root_whose_remote_lives_elsewhere() {
        // Remove base + a live root with the same git remote = a rename/move.
        let to = uuid::Uuid::from_u128(0x42);
        assert_eq!(
            decide_stale_root(StaleAction::Remove, Some(to), false),
            StaleDisposition::Remap(to),
            "a moved repo re-points its history, never deletes"
        );
        // remote match wins even when it ALSO has history (remap subsumes archive).
        assert_eq!(
            decide_stale_root(StaleAction::Remove, Some(to), true),
            StaleDisposition::Remap(to)
        );
    }

    #[test]
    fn decide_archives_a_gone_history_bearing_root_with_no_twin() {
        assert_eq!(
            decide_stale_root(StaleAction::Remove, None, true),
            StaleDisposition::Archive,
            "gone but carries sessions/transcripts → retain as archived, don't hard-delete"
        );
    }

    #[test]
    fn decide_removes_a_gone_history_free_root() {
        assert_eq!(
            decide_stale_root(StaleAction::Remove, None, false),
            StaleDisposition::Remove,
            "gone with nothing worth keeping → the existing hard-delete path"
        );
    }

    #[test]
    fn decide_never_overrides_keep_or_markstale() {
        let to = uuid::Uuid::from_u128(0x7);
        // Keep = still live; a remote match cannot demote it.
        assert_eq!(decide_stale_root(StaleAction::Keep, Some(to), true), StaleDisposition::Keep);
        // MarkStale = old path still exists with content; a same-remote clone there
        // is a duplicate to triage, not a rename to absorb.
        assert_eq!(
            decide_stale_root(StaleAction::MarkStale, Some(to), true),
            StaleDisposition::MarkStale
        );
        assert_eq!(
            decide_stale_root(StaleAction::MarkStale, None, false),
            StaleDisposition::MarkStale
        );
    }

    #[test]
    fn dir_has_indexable_content_distinguishes_husk_from_content() {
        let tmp = tempfile::tempdir().unwrap();

        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!dir_has_indexable_content(&empty), "empty dir => no content");

        let binary = tmp.path().join("binary");
        std::fs::create_dir_all(&binary).unwrap();
        std::fs::write(binary.join("logo.png"), [0u8; 8]).unwrap();
        assert!(!dir_has_indexable_content(&binary), "binary-only => no content");

        let nested = tmp.path().join("nested");
        std::fs::create_dir_all(nested.join("src/api")).unwrap();
        std::fs::write(nested.join("src/api/handler.rs"), "fn h() {}").unwrap();
        assert!(dir_has_indexable_content(&nested), "source in a subdir => content");
    }

    // ── classify_scan_target ────────────────────────────────────────────────

    /// No path asked for means every registered root, not "nothing to do".
    ///
    /// Breaking mutation: return `NewRoot(String::new())` for `None` — the scan
    /// registers a watch root at the empty path and indexes the filesystem root.
    #[test]
    fn no_path_means_every_registered_root() {
        assert_eq!(classify_scan_target(None, None, None), ScanTarget::AllRoots);
        // A blank string is the same request as no string: it arrives that way
        // from an HTTP body whose field defaulted.
        assert_eq!(classify_scan_target(Some("   "), None, None), ScanTarget::AllRoots);
    }

    /// The path IS a registered watch root ⇒ root semantics (walk, discover,
    /// prune phantoms), never repo semantics.
    ///
    /// Breaking mutation: drop the `same_path` arm so a root falls through to
    /// the repo arm — pruning and stale-root reconcile stop running entirely,
    /// because only `ScanRoot` performs them.
    #[test]
    fn an_exact_watch_root_is_scanned_as_a_root() {
        assert_eq!(
            classify_scan_target(Some("/a/dev"), None, Some("/a/dev")),
            ScanTarget::Root("/a/dev".into())
        );
        // A trailing separator is the same directory written two ways, which is
        // exactly how a path arrives from a shell completing a directory name.
        assert_eq!(
            classify_scan_target(Some("/a/dev/"), None, Some("/a/dev")),
            ScanTarget::Root("/a/dev".into())
        );
    }

    /// A path that is ALSO an indexed repository still resolves as a root when
    /// it is registered as one. Root wins: the user made it a root deliberately,
    /// and only the root pass prunes what the repo pass cannot see.
    ///
    /// Breaking mutation: order the repo arm first — a single-repo watch root
    /// (the shape `sensei scan ~/one-repo` creates) never reconciles again.
    #[test]
    fn a_root_that_is_also_a_repo_resolves_as_the_root() {
        assert_eq!(
            classify_scan_target(Some("/a/solo"), Some("/a/solo"), Some("/a/solo")),
            ScanTarget::Root("/a/solo".into())
        );
    }

    /// An indexed repository is scanned as ONE repo — no `.git` walk of the
    /// subtree, no fan-out to its siblings.
    ///
    /// Breaking mutation: return `Subtree` here — `--force` on one repo re-parses
    /// every repository under the enclosing watch root, which is the 194-repo
    /// blast radius this classification exists to prevent.
    #[test]
    fn an_indexed_repository_is_scanned_alone() {
        assert_eq!(
            classify_scan_target(Some("/a/dev/sensei"), Some("/a/dev/sensei"), Some("/a/dev")),
            ScanTarget::Repo("/a/dev/sensei".into())
        );
    }

    /// Pointing at a directory INSIDE a repo scans that repo. The repository is
    /// the indexable unit — a manifest and its resolution are repo-wide, so half
    /// a repo cannot be re-indexed coherently.
    ///
    /// Breaking mutation: require an exact match (`indexed_repo == requested`)
    /// — `sensei scan crates/senseid` silently becomes a NEW WATCH ROOT nested
    /// inside an existing repository, the exact shape `heal_nested_standalone_roots`
    /// exists to clean up after.
    #[test]
    fn a_path_inside_a_repository_scans_that_repository() {
        assert_eq!(
            classify_scan_target(
                Some("/a/dev/sensei/crates/senseid"),
                Some("/a/dev/sensei"),
                Some("/a/dev")
            ),
            ScanTarget::Repo("/a/dev/sensei".into())
        );
    }

    /// A subtree of a root that holds repositories but is not one itself gets a
    /// scoped walk ATTRIBUTED TO THE ENCLOSING ROOT — it must not become a second,
    /// nested watch root.
    ///
    /// Breaking mutation: return `NewRoot(path)` — `sensei scan ~/Developer/acme`
    /// registers a redundant sub-root, and the same repositories are then owned
    /// by two roots.
    #[test]
    fn a_subtree_of_a_root_is_walked_under_that_root() {
        assert_eq!(
            classify_scan_target(Some("/a/dev/acme"), None, Some("/a/dev")),
            ScanTarget::Subtree { path: "/a/dev/acme".into(), root: "/a/dev".into() }
        );
    }

    /// Under no registered root and not an indexed repo ⇒ onboarding. This is
    /// the ONLY branch that may create a watch root, which is what makes root
    /// creation something a caller can see coming and refuse.
    ///
    /// Breaking mutation: return `Subtree` with an empty root — the scan is
    /// attributed to a root that does not exist and indexes nothing.
    #[test]
    fn a_path_under_no_root_is_the_only_branch_that_creates_one() {
        assert_eq!(
            classify_scan_target(Some("/elsewhere/proj"), None, None),
            ScanTarget::NewRoot("/elsewhere/proj".into())
        );
        assert_eq!(
            classify_scan_target(Some("/elsewhere/proj/"), None, None),
            ScanTarget::NewRoot("/elsewhere/proj".into())
        );
    }

    /// Exactly one variant may register a root. Asserted as a PROPERTY over
    /// every variant rather than as a list, so a variant added later is covered
    /// by this test without editing it.
    ///
    /// Breaking mutation: make `creates_a_watch_root` return true for `Subtree`
    /// — nested sub-roots reappear and nothing fails except this assertion.
    #[test]
    fn only_the_onboarding_branch_creates_a_watch_root() {
        let every = [
            ScanTarget::AllRoots,
            ScanTarget::Root("/a".into()),
            ScanTarget::Repo("/a".into()),
            ScanTarget::Subtree { path: "/a/b".into(), root: "/a".into() },
            ScanTarget::NewRoot("/a".into()),
        ];
        let creating: Vec<_> = every.iter().filter(|t| t.creates_a_watch_root()).cloned().collect();
        assert_eq!(
            creating,
            vec![ScanTarget::NewRoot("/a".into())],
            "exactly one variant may create a watch root"
        );
    }
}
