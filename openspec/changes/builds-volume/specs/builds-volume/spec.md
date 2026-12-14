# builds-volume

## ADDED Requirements

### Requirement: Disk-derived link status

Discovery SHALL derive each workspace's build-dir state from
disk alone — a `target/` symlink to its volume folder is
linked; a symlink elsewhere is reported as-is; a real directory
holding git-tracked files is tracked; anything else is unlinked
with its on-disk size. Folder names SHALL follow the
`link-build-dir` scheme (workspace path relative to the name
root, separators joined by `__`).

#### Scenario: linked workspace

- **WHEN** status runs over a workspace whose `target/` symlinks
  to its volume folder containing `CACHEDIR.TAG`
- **THEN** the workspace reports linked with that folder

#### Scenario: unlinked workspace with a real target

- **WHEN** a workspace's `target/` is a real directory with no
  git-tracked files
- **THEN** it reports unlinked with a positive size

### Requirement: Reclaim dry-run report

The reclaim report SHALL list cargo-tagged cache directories
and `.stale-*` copies idle beyond keep-days — skipping nested
caches, git-tracked directories, and anything touched within
keep-days — with sizes. Reporting SHALL NOT delete or modify
anything.

#### Scenario: idle stale copy reported, recent cache kept

- **WHEN** the volume holds a `.stale-*` copy untouched for
  longer than keep-days and a cache touched today
- **THEN** the stale copy is a reclaim candidate and the recent
  cache is not

### Requirement: Scheduled fail-open reclaim

The daemon SHALL reclaim on a cadence: candidates from the
dry-run report are cleaned (`cargo clean --target-dir`), stale
copies left deleted, cleaned caches under the volume recreated
empty so symlinks never dangle. A failed candidate SHALL be
recorded and skipped — never stop the pass — and a missing
volume SHALL be a no-op. Keep-days and the volume root SHALL
be operator-configurable (`builds_volume.keep_days`,
`builds_volume.root`).

#### Scenario: scheduled reclaim

- **WHEN** the tick runs and the volume holds an idle stale copy
- **THEN** the copy is removed and the pass reports it cleaned
