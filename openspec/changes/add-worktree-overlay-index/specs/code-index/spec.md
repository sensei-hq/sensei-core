## ADDED Requirements

### Requirement: Linked worktree detection
The indexer SHALL recognise a linked git worktree by its `.git` file whose `gitdir` contains a `commondir`, and SHALL
record each checkout's git common dir. A `.git` file without a `commondir` (a submodule gitlink) SHALL NOT be treated
as a worktree.

#### Scenario: Worktree shares the main checkout's store
- **WHEN** a folder's `.git` is a file naming `<repo>/.git/worktrees/<name>`
- **THEN** its recorded common dir equals `<repo>/.git`, the main checkout's

#### Scenario: Submodule gitlink
- **WHEN** a folder's `.git` file names a gitdir with no `commondir`
- **THEN** it is not treated as a linked worktree

### Requirement: Worktree branch
The indexer SHALL record a linked worktree's checked-out branch from its own gitdir's `HEAD`, and SHALL react when
that `HEAD` is rewritten.

#### Scenario: Branch recorded
- **WHEN** a worktree on branch `fix/x` is scanned
- **THEN** its folder's `branch` is `fix/x`

#### Scenario: Branch switch in a worktree
- **WHEN** `<common>/.git/worktrees/<name>/HEAD` is written
- **THEN** the worktree whose gitdir that is gets updated

### Requirement: Core branch selection
Each repository store SHALL have one core: the index of one commit chosen from, in order, the target of
`origin/HEAD`, `origin/main` or `main`, `origin/master` or `master`, `origin/develop` or `develop`, else the main
checkout's HEAD. The indexer SHALL NOT create refs, branches or worktrees in the repository, and SHALL NOT fetch.

#### Scenario: Default branch present
- **WHEN** `origin/HEAD` points at `origin/main`
- **THEN** the core is `origin/main`'s commit

#### Scenario: Develop only
- **WHEN** the store has no `main` or `master` ref, local or remote, and has `develop`
- **THEN** the core is `develop`'s commit

#### Scenario: Main appears later
- **WHEN** a fetch creates `origin/main` in a store whose core is `develop`
- **THEN** the core switches to `origin/main`'s commit, re-indexing only the paths that differ between the two

#### Scenario: Repository left untouched
- **WHEN** a core is built
- **THEN** the repository's refs and `git worktree list` are unchanged

### Requirement: Core follows its branch
When the core's ref moves from commit A to B, the indexer SHALL re-index only the paths that differ between A and B.

#### Scenario: Fetch moves main
- **WHEN** `origin/main` advances and one file changed
- **THEN** only that file is re-indexed in the core

### Requirement: Checkout overlays
Every checkout in a store with a core SHALL store index rows only for files git reports as modified, added or
untracked relative to the core commit, and SHALL record each file git reports as deleted as a removal.

#### Scenario: Unchanged file
- **WHEN** a checkout's file matches the core commit
- **THEN** the checkout stores no row for it

#### Scenario: Changed file
- **WHEN** git reports the file modified relative to the core
- **THEN** the checkout stores that file's rows as an override

#### Scenario: Deleted file
- **WHEN** git reports a core file deleted in the checkout
- **THEN** the checkout records a removal for that path

### Requirement: Branch switch is a diff
A branch switch, commit or rebase in a checkout SHALL update its overlay by the change in git's diff against the core,
not by re-indexing the checkout.

#### Scenario: Switch between branches
- **WHEN** a checkout switches from `develop` to `main` and the core is `main`
- **THEN** its overrides are dropped, and no unchanged file is re-indexed

### Requirement: Checkout view
A read over a checkout SHALL see its overrides, plus the core's rows for paths it neither overrides nor removes.
Calls SHALL resolve across that boundary in both directions.

#### Scenario: Overridden symbol
- **WHEN** a checkout changes function `f` and a read in its view asks for `f`
- **THEN** it returns the checkout's `f` only

#### Scenario: Removed file
- **WHEN** a checkout deletes a file
- **THEN** that file's symbols are absent from its view

#### Scenario: Call into the core
- **WHEN** an overridden file calls `g`, defined in a file the checkout did not change
- **THEN** the call resolves to the core's `g`

#### Scenario: Core caller of an overridden symbol
- **WHEN** an unchanged file calls `f` and the checkout overrides `f`'s file
- **THEN** callers of the checkout's `f` include that caller

### Requirement: One result per symbol in workspace scope
A workspace-scoped read SHALL read each store's main-checkout view, unless the request's working directory or named
folder resolves to a linked worktree, in which case it SHALL read that worktree's view.

#### Scenario: Workspace search
- **WHEN** a symbol exists in a main checkout and two of its worktrees, and a search is scoped to the workspace
- **THEN** it returns one result, from the main checkout's view

#### Scenario: Search from a worktree
- **WHEN** the same search is made from a working directory inside a worktree
- **THEN** it returns one result, from that worktree's view
