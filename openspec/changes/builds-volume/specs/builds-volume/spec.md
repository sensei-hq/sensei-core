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

### Requirement: Silent link-on-register and repair

Once the builds volume exists (the daemon SHALL NOT create it —
creation is the approved onboarding setup step), the daemon SHALL
silently link every discovered unlinked workspace and repair broken
links by the same move, leaving linked (missing folder recreated),
other-symlink, git-tracked, volume-internal, and
exclusion-opted-out workspaces untouched. There is no daemon-side
consent list: exclusions are the user's existing ignore
configuration. Failures are recorded per workspace, never stop the
pass, and a failed move leaves a working local `target/`.

#### Scenario: new workspace links silently

- **WHEN** a discovered workspace holds a real `target/` directory
  and the volume exists
- **THEN** `target/` is a symlink to its volume folder holding the
  moved contents and a `CACHEDIR.TAG`, and the link is hidden from
  git via `.git/info/exclude`

#### Scenario: workspace without a target yet links directly

- **WHEN** a discovered workspace has no `target/` at all
- **THEN** its volume folder is created with a `CACHEDIR.TAG` and
  `target/` symlinks to it

#### Scenario: repair after a stray cargo clean

- **WHEN** a previously linked workspace's symlink is gone and a real
  local `target/` exists again beside a non-empty volume folder
- **THEN** the volume folder is set aside as `.stale-<ts>`, the local
  `target/` moves onto the volume, and the symlink is restored

#### Scenario: opted-out and left-alone workspaces stay untouched

- **WHEN** a workspace sits under a watch-root exclusion prefix, its
  `target/` is git-tracked, or it symlinks elsewhere
- **THEN** the pass does not move or replace anything for it

#### Scenario: missing volume is a no-op

- **WHEN** the configured volume root does not exist
- **THEN** the pass changes nothing on disk

### Requirement: Build volume setup in install/configure

The install/configure surfaces (CLI doctor and the app setup wizard)
SHALL report whether the configured builds volume exists and, when
it does not, offer the approved creation step: explaining the
silent-linking model, then creating the volume on the boot volume's
APFS container (`diskutil apfs addVolume <container> APFS <name>`).
Creation SHALL happen only from that explicit user action — never
from a daemon tick — and SHALL refuse with a named reason when the
container cannot be identified or the creation command fails.

#### Scenario: volume already exists

- **WHEN** install/configure runs and the configured root is a
  directory
- **THEN** the step reports the volume ready and creates nothing

#### Scenario: approved creation on the boot container

- **WHEN** the user approves setup and no volume exists
- **THEN** the volume is created on the boot volume's APFS container
  and the daemon ticks begin linking on their next pass

#### Scenario: unidentifiable container refuses

- **WHEN** the boot volume's APFS container cannot be determined
- **THEN** setup refuses with a named reason and creates nothing
