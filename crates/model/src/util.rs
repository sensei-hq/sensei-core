//! Small pure helpers shared across layers: JSON field reads and request-field
//! validation. No store, no state, so any module may use them.

/// Validate a federation / Dōjō endpoint URL before a bearer token is ever sent
/// to it: parse it and require `https` unless the host is *exactly* a loopback
/// (so `http://127.0.0.1.evil.com` can't smuggle the token to an attacker host
/// in cleartext). `resource` names the field for the error message (e.g.
/// `"source url"`, `"registry url"`). Returns the parsed URL or a
/// human-readable reason. Shared by the federation and Dōjō registration paths.
pub fn require_secure_url(raw: &str, resource: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(raw).map_err(|_| format!("invalid {resource}"))?;
    let is_loopback =
        matches!(parsed.host_str(), Some("127.0.0.1") | Some("::1") | Some("localhost"));
    if parsed.scheme() != "https" && !is_loopback {
        return Err(format!("non-loopback {resource} must be https"));
    }
    Ok(parsed)
}

/// Validate that `value` is one of `allowed`, returning a field-named error
/// otherwise. The shared enum-membership check behind the Dōjō membership
/// (`dojo::memberships`) and collective-preferences (`collective::preferences`)
/// validators — keeps the `invalid {field}: … (allowed: …)` message identical
/// across every enum-typed API field.
pub fn require_member_of(value: &str, allowed: &[&str], field: &str) -> Result<(), String> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(format!("invalid {field}: {value:?} (allowed: {})", allowed.join(", ")))
    }
}

/// Extract a UUID from a JSON value's string field.
pub fn json_uuid(v: &serde_json::Value) -> Option<uuid::Uuid> {
    v.as_str().and_then(|s| uuid::Uuid::parse_str(s).ok())
}

/// Read one optional string-enum field from a request body: absent/null takes
/// `default`; a present value must be a string and a member of `allowed`
/// (validated via [`require_member_of`], so the message is identical everywhere).
/// Shared by the collective-preferences and stance validators — one parser for
/// "optional enum field, default when absent".
pub fn parse_enum_field(
    body: &serde_json::Value,
    field: &str,
    allowed: &[&str],
    default: &str,
) -> Result<String, String> {
    match body.get(field) {
        None | Some(serde_json::Value::Null) => Ok(default.to_string()),
        Some(v) => {
            let s = v.as_str().ok_or_else(|| format!("{field} must be a string"))?;
            require_member_of(s, allowed, field)?;
            Ok(s.to_string())
        }
    }
}
