//! Which checkout and branch each result row came from.
//!
//! A row's `file_path` is repo-relative, so in a workspace of several
//! repositories (and, with overlays, of two layers of one) the same path names
//! different files. Every row that carries a node id (`id` or `node_id`) is
//! tagged from one lookup, whatever tool built it.

use std::collections::HashMap;

/// Where one node lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    /// The checkout root (a git or standalone folder) holding the file.
    pub checkout: String,
    pub branch: Option<String>,
    /// The file's absolute path.
    pub file: String,
    /// The file's mtime (unix ms) when it was indexed.
    pub indexed_mtime: i64,
}

/// Every node id named by an object in `value` (under `id` or `node_id`).
pub fn node_ids(value: &serde_json::Value) -> Vec<uuid::Uuid> {
    let mut out = Vec::new();
    walk(value, &mut |obj| {
        if let Some(id) = own_id(obj) {
            out.push(id);
        }
    });
    out.sort_unstable();
    out.dedup();
    out
}

/// Tag every object in `value` whose node id is in `known` with its
/// `checkout` and `branch`.
pub fn annotate(value: &mut serde_json::Value, known: &HashMap<uuid::Uuid, Provenance>) {
    walk_mut(value, &mut |obj| {
        if let Some(p) = own_id(obj).and_then(|id| known.get(&id)) {
            obj.insert("checkout".into(), serde_json::json!(p.checkout));
            obj.insert("branch".into(), serde_json::json!(p.branch));
        }
    });
}

/// The node id an object names, under `id` or `node_id`.
fn own_id(obj: &serde_json::Map<String, serde_json::Value>) -> Option<uuid::Uuid> {
    ["id", "node_id"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(|v| v.as_str()).and_then(|s| s.parse().ok()))
}

fn walk(
    value: &serde_json::Value,
    f: &mut impl FnMut(&serde_json::Map<String, serde_json::Value>),
) {
    match value {
        serde_json::Value::Object(obj) => {
            f(obj);
            obj.values().for_each(|v| walk(v, f));
        }
        serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, f)),
        _ => {}
    }
}

fn walk_mut(
    value: &mut serde_json::Value,
    f: &mut impl FnMut(&mut serde_json::Map<String, serde_json::Value>),
) {
    match value {
        serde_json::Value::Object(obj) => {
            f(obj);
            obj.values_mut().for_each(|v| walk_mut(v, f));
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| walk_mut(v, f)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prov(checkout: &str, branch: &str) -> Provenance {
        Provenance {
            checkout: checkout.into(),
            branch: Some(branch.into()),
            file: format!("{checkout}/src/x.rs"),
            indexed_mtime: 1,
        }
    }

    /// Breaking mutation: look only at the top level — callers sit under
    /// `callers`, an impact radius under `reached`, and both stay untagged.
    #[test]
    fn rows_are_tagged_wherever_they_sit() {
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let unknown = uuid::Uuid::new_v4();
        let mut v = json!({
            "functions": [{ "id": a.to_string(), "name": "f" }],
            "reached":   [{ "node_id": b.to_string(), "name": "g" }],
            "other":     [{ "id": unknown.to_string() }, { "id": "not-a-uuid" }],
        });
        let mut ids = node_ids(&v);
        ids.sort();
        let mut want = vec![a, b, unknown];
        want.sort();
        assert_eq!(ids, want, "every uuid id, nested or not");

        let known = HashMap::from([(a, prov("/r/main", "main")), (b, prov("/r/lane", "fix/x"))]);
        annotate(&mut v, &known);
        assert_eq!(v["functions"][0]["checkout"], "/r/main");
        assert_eq!(v["functions"][0]["branch"], "main");
        assert_eq!(v["reached"][0]["checkout"], "/r/lane");
        assert_eq!(v["reached"][0]["branch"], "fix/x");
        assert!(v["other"][0].get("checkout").is_none(), "an unknown id is left alone");
    }
}
