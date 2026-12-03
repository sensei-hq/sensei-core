# Release toggle manifests (#549)

`v1.toggles.json` is the UNSIGNED v1 payload — the source of truth for which
modules v1 exposes. The release pipeline signs it (`sensei release
sign-manifest`) and ships the signed file next to the daemon binary; the
daemon only ever verifies.

The dojo registry mirrors these states:
`database/import/staging/feature_toggles.jsonl` must carry the same 16
states. A release change edits all three together: this file, the JSONL
seed, and the pin test (`v1_source_carries_the_v1_module_states` in
`crates/foundation/src/toggles.rs`).

## Local override (sensei power-user path)

Set daemon config `toggles.local_overrides` to JSON
`{"module": "on"|"off"}` (e.g. via the config API). It layers over the
manifest AND any push-down, takes effect on daemon restart, and is
never silent: the daemon logs `toggles: local overrides active` at
startup and the observatory footer badges "modified toggles" (hover
names the modules). Unknown module ids and bad states are ignored with
a warning. Delete the key and restart to return to the manifest.
