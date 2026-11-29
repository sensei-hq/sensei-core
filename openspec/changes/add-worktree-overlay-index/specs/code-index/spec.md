## ADDED Requirements

### Requirement: Linked worktree detection
The indexer SHALL recognise a linked git worktree by its `.git` file whose `gitdir` contains a `commondir`, and SHALL
link the worktree's folder to its main checkout's folder when that checkout is indexed. A `.git` file without a
`commondir` (a submodule gitlink) SHALL NOT be treated as a worktree.

#### Scenario: Worktree linked to its indexed main checkout
- **WHEN** a folder's `.git` is a file naming `<repo>/.git/worktrees/<name>` and `<repo>` is an indexed folder
- **THEN** the worktree folder's `base_folder_id` is `<repo>`'s folder id

#### Scenario: Main checkout not indexed
- **WHEN** a worktree's main checkout is outside every watch root
- **THEN** the worktree has no base and is indexed in full

#### Scenario: Submodule gitlink
- **WHEN** a folder's `.git` file names a gitdir with no `commondir`
- **THEN** the folder has no base

### Requirement: Worktree branch
The indexer SHALL record a linked worktree's checked-out branch from its own gitdir's `HEAD`, and SHALL reconcile the
worktree when that `HEAD` is rewritten.

#### Scenario: Branch recorded
- **WHEN** a worktree on branch `fix/x` is scanned
- **THEN** its folder's `branch` is `fix/x`

#### Scenario: Branch switch in a worktree
- **WHEN** `<common>/.git/worktrees/<name>/HEAD` is written
- **THEN** the worktree whose gitdir that is gets reconciled

### Requirement: One checkout per repository in workspace scope
A workspace-scoped read SHALL return results from each repository's main checkout only, unless the request's
working directory or named folder resolves to a linked worktree, in which case it SHALL read that worktree's view.

#### Scenario: Workspace search
- **WHEN** a symbol exists in a main checkout and in two of its worktrees, and a search is scoped to the workspace
- **THEN** it returns one result, from the main checkout

#### Scenario: Search from a worktree
- **WHEN** the same search is made from a working directory inside a worktree
- **THEN** it returns one result, from that worktree's view

### Requirement: Overlay storage
A linked worktree with a base SHALL store index rows only for files whose content differs from the base or that the
base lacks, and SHALL record each base file the worktree lacks as a removal.

#### Scenario: Identical file
- **WHEN** a worktree file has the same content hash as the base's file at that path
- **THEN** the worktree stores no row for it

#### Scenario: Changed file
- **WHEN** the hashes differ
- **THEN** the worktree stores that file's rows as an override

#### Scenario: File deleted in the worktree
- **WHEN** the base has a path the worktree does not
- **THEN** the worktree records a removal for that path

### Requirement: Overlay view
A read over a worktree with a base SHALL see its overrides, plus the base's rows for paths it neither overrides nor
removes. Calls SHALL resolve across that boundary in both directions.

#### Scenario: Overridden symbol
- **WHEN** a worktree changes function `f` and a read in its view asks for `f`
- **THEN** it returns the worktree's `f` only

#### Scenario: Removed file
- **WHEN** a worktree deletes a file
- **THEN** that file's symbols are absent from its view

#### Scenario: Call into the base
- **WHEN** an overridden file calls `g`, defined in a file the worktree did not touch
- **THEN** the call resolves to the base's `g`

#### Scenario: Base caller of an overridden symbol
- **WHEN** an untouched base file calls `f` and the worktree overrides `f`'s file
- **THEN** callers of the worktree's `f` include that base caller

### Requirement: Overlay follows its base
When a base file changes, every worktree on that base SHALL re-compare that path, gaining an override when the
contents now differ and dropping its override when they now match.

#### Scenario: Base catches up
- **WHEN** a worktree overrides a file and the base changes to the same content
- **THEN** the override is dropped and the worktree's view reads the base's rows

#### Scenario: Base moves away
- **WHEN** the base changes a file the worktree had not overridden
- **THEN** the worktree gains an override holding its own unchanged content
