//! Repo-level metadata scanners — icon detection, external link extraction, solution matching.
//!
//! Each scanner is a pure function that takes a repo path and returns structured results.
//! Called from process_git_folder after file discovery, before task enqueuing.

mod frontmatter;
mod icons;
mod solutions;
mod summary;

// The readers' public surface.
pub use frontmatter::{
    Frontmatter, find_readme, folder_role_from_frontmatter, icon_is_url,
    migrate_readme_workspace_key, read_frontmatter, slugify, write_frontmatter,
};
pub use icons::scan_icons;
pub use summary::extract_summary;
