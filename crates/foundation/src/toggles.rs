//! Release toggle manifest (#549): which modules a release exposes.
//!
//! The manifest is signed (ed25519) at release time; the daemon and the dojo
//! verify before honoring it. Verification failure fails closed to the last
//! good manifest, loudly — never to an all-open default.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One module's release state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModuleState {
    /// "on" or "off". Anything else is treated as off by readers.
    pub state: String,
}

/// Which modules a release exposes. `BTreeMap` keeps the serialized key
/// order canonical, so signing is deterministic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToggleManifest {
    pub release: String,
    pub modules: BTreeMap<String, ModuleState>,
}

/// A manifest plus its detached signature (base64) and the signing key id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedManifest {
    pub manifest: ToggleManifest,
    pub signature: String,
    pub key_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToggleError {
    BadSignature,
    BadEncoding(String),
}

impl std::fmt::Display for ToggleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToggleError::BadSignature => write!(f, "toggle manifest signature invalid"),
            ToggleError::BadEncoding(e) => write!(f, "toggle manifest encoding invalid: {e}"),
        }
    }
}

impl std::error::Error for ToggleError {}

fn canonical_bytes(manifest: &ToggleManifest) -> Vec<u8> {
    serde_json::to_vec(manifest).unwrap_or_default()
}

/// Sign a manifest. Used by the release tooling only — never by the daemon.
pub fn sign_manifest(manifest: &ToggleManifest, key: &SigningKey, key_id: &str) -> SignedManifest {
    use base64::Engine;
    let sig: Signature = key.sign(&canonical_bytes(manifest));
    SignedManifest {
        manifest: manifest.clone(),
        signature: base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
        key_id: key_id.to_string(),
    }
}

/// Verify a signed manifest against the release public key. Returns the
/// manifest on success; any failure (bad base64, bad length, bad
/// signature) is an error the caller must fail closed on.
pub fn verify_manifest<'a>(
    signed: &'a SignedManifest,
    key: &VerifyingKey,
) -> Result<&'a ToggleManifest, ToggleError> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(signed.signature.as_bytes())
        .map_err(|e| ToggleError::BadEncoding(e.to_string()))?;
    let sig = Signature::from_slice(&bytes).map_err(|e| ToggleError::BadEncoding(e.to_string()))?;
    key.verify(&canonical_bytes(&signed.manifest), &sig).map_err(|_| ToggleError::BadSignature)?;
    Ok(&signed.manifest)
}

/// Whether a module is on in a manifest. Unknown modules and unknown
/// states read as off — fail closed.
pub fn module_on(manifest: &ToggleManifest, module: &str) -> bool {
    manifest.modules.get(module).map(|m| m.state == "on").unwrap_or(false)
}

/// Dev-only release public key (hex). Release builds MUST set
/// `SENSEI_RELEASE_PUBKEY` at compile time; when this fallback is active
/// consumers log loudly on every boot. Nothing in the repo signs with its
/// private half, so a dev build only ever verifies test manifests.
pub const DEV_RELEASE_PUBKEY_HEX: &str =
    "f680f86f680351a7b6053edeed9369fa966d3239d6e592616734867f1c3c672d";

/// Whether the active key is the dev fallback (for the boot log).
pub fn using_dev_key() -> bool {
    option_env!("SENSEI_RELEASE_PUBKEY").is_none()
}

/// The release public key: `SENSEI_RELEASE_PUBKEY` at compile time, else
/// the dev fallback. Unparseable configured keys fail closed to the dev
/// key — a typo must never brick boot.
pub fn release_pubkey() -> VerifyingKey {
    let hex = option_env!("SENSEI_RELEASE_PUBKEY").unwrap_or(DEV_RELEASE_PUBKEY_HEX);
    parse_pubkey(hex)
        .unwrap_or_else(|| parse_pubkey(DEV_RELEASE_PUBKEY_HEX).expect("dev pubkey valid"))
}

fn parse_pubkey(hex: &str) -> Option<VerifyingKey> {
    if hex.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        bytes[i] = u8::from_str_radix(s, 16).ok()?;
    }
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Manifest location: `SENSEI_TOGGLES_MANIFEST`, else beside the running
/// binary (where releases ship it). Shared by the daemon and the MCP
/// server so both binaries read the same signed file.
pub fn manifest_path() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("SENSEI_TOGGLES_MANIFEST") {
        return std::path::PathBuf::from(p);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("toggles.manifest.json")))
        .unwrap_or_else(|| std::path::PathBuf::from("toggles.manifest.json"))
}

/// The checked-in v1 payload (`crates/foundation/toggles/v1.toggles.json`):
/// the source the release pipeline signs, and — compiled in — the defaults a
/// daemon without a manifest file beside its binary boots with. Releases
/// ship the signed file; installs packaged without it (dev builds,
/// tarballs) still honor the v1 states instead of silently opening every
/// module. A release change edits the JSON and the pinning test together.
const V1_SOURCE: &str = include_str!("../toggles/v1.toggles.json");

/// The embedded v1 manifest: the checked-in payload parsed. Compiled into
/// the binary, so trusting it needs no signature — it is already code.
///
/// # Panics
/// Never in practice: the pinning test parses the same bytes.
pub fn embedded_v1_manifest() -> ToggleManifest {
    serde_json::from_str(V1_SOURCE).expect("embedded v1 toggles manifest is valid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ToggleManifest {
        ToggleManifest {
            release: "v1.0.0".to_string(),
            modules: [
                ("relay-crews".to_string(), ModuleState { state: "on".to_string() }),
                ("trackers".to_string(), ModuleState { state: "off".to_string() }),
            ]
            .into_iter()
            .collect(),
        }
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let (sk, vk) = test_keypair();
        let signed = sign_manifest(&sample(), &sk, "test-key-1");
        let back = verify_manifest(&signed, &vk).expect("valid signature verifies");
        assert_eq!(back.modules["relay-crews"].state, "on");
    }

    /// Fail-closed reads (#86): an unknown module, or a state that is not
    /// exactly "on", reads as off — never as a default-on.
    #[test]
    fn unknown_module_and_unknown_state_read_as_off() {
        let mut m = sample();
        assert!(module_on(&m, "relay-crews"));
        assert!(!module_on(&m, "trackers"));
        assert!(!module_on(&m, "no-such-module"));
        m.modules.get_mut("relay-crews").unwrap().state = "yes".to_string();
        assert!(!module_on(&m, "relay-crews"), "a non-\"on\" state is off");
    }

    #[test]
    fn tampered_manifest_fails_verification() {
        let (sk, vk) = test_keypair();
        let mut signed = sign_manifest(&sample(), &sk, "test-key-1");
        signed.manifest.modules.get_mut("trackers").unwrap().state = "on".to_string();
        assert!(verify_manifest(&signed, &vk).is_err());
    }

    #[test]
    fn wrong_key_fails_verification() {
        let (sk, _) = test_keypair();
        let (_, other) = test_keypair();
        let signed = sign_manifest(&sample(), &sk, "test-key-1");
        assert!(verify_manifest(&signed, &other).is_err());
    }

    /// Pins the embedded v1 payload's exact states (spec §Module map):
    /// 13 on, 4 off. A silent
    /// default flip must fail loudly here.

    #[test]
    fn v1_source_carries_the_v1_module_states() {
        let manifest: ToggleManifest =
            serde_json::from_str(V1_SOURCE).expect("v1 source is valid manifest JSON");
        assert_eq!(manifest.release, "v1");
        let on = [
            "setup-assistants",
            "health-ops",
            "observatory-home",
            "runs-planning",
            "relay",
            "code-intelligence",
            "diagrams-codemap",
            "sessions-analysis",
            "learnings-knowledge",
            "inference-gateway",
            "governance-scopes",
            "dojo-collab",
            "workflow-commands",
        ];
        let off =
            ["metrics-impact", "delivery-trackers", "libraries-docs", "instruments-marketplace"];
        assert_eq!(manifest.modules.len(), on.len() + off.len(), "v1 names exactly 16 modules");
        for m in on {
            assert!(module_on(&manifest, m), "{m} is on in v1");
        }
        for m in off {
            assert!(!module_on(&manifest, m), "{m} is off in v1");
        }
    }

    fn test_keypair() -> (ed25519_dalek::SigningKey, ed25519_dalek::VerifyingKey) {
        static NEXT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
        // Deterministic distinct keys (no RNG): each call mints the next one.
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut bytes = [0u8; 32];
        bytes[0] = n;
        bytes[31] = n.wrapping_mul(7).max(1);
        let sk = ed25519_dalek::SigningKey::from_bytes(&bytes);
        let vk = sk.verifying_key();
        (sk, vk)
    }
}
