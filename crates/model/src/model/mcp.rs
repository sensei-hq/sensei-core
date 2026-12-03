//! How an MCP tool source is named on screen. Discovering the tools is
//! [`crate::tool_discovery`].

/// Friendly display name for a tool source. Strips a leading `plugin_` and
/// collapses a duplicated `<x>_<x>` tail to one, so `plugin_sensei_sensei` →
/// "sensei" and `plugin_playwright_playwright` → "playwright"; a bare `svelte`
/// stays "svelte"; the built-in bucket reads "built-ins". The raw `source_key`
/// is still what the grid groups on — this only shapes the label.
pub fn pretty_source_name(source_type: &str, source_key: &str) -> String {
    if source_type == "builtin" {
        return "built-ins".to_string();
    }
    let s = source_key.strip_prefix("plugin_").unwrap_or(source_key);
    if let Some((a, b)) = s.split_once('_')
        && a == b
    {
        return a.to_string();
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_source_name_labels() {
        // plugin_<x>_<x> collapses to the bare name.
        assert_eq!(pretty_source_name("mcp", "plugin_sensei_sensei"), "sensei");
        assert_eq!(pretty_source_name("mcp", "plugin_playwright_playwright"), "playwright");
        // A plain single-segment key is left as-is.
        assert_eq!(pretty_source_name("mcp", "svelte"), "svelte");
        assert_eq!(pretty_source_name("mcp", "playwright"), "playwright");
        // A leading plugin_ with a distinct tail keeps the remainder.
        assert_eq!(pretty_source_name("mcp", "plugin_foo_bar"), "foo_bar");
        // The built-in bucket gets a friendly label regardless of key.
        assert_eq!(pretty_source_name("builtin", "builtin"), "built-ins");
    }
}
