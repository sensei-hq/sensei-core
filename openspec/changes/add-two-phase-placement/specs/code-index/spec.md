## ADDED Requirements

### Requirement: Edits land before their compile
A live parse of a compiled-language file whose project has no current compile SHALL index the file's symbols without
waiting, SHALL label every call in it `placement_pending`, and SHALL queue a placement pass that re-parses the file
once a fresh compile lands. A parse that is not live SHALL wait for the compile. No call in a compiled language SHALL
be placed from syntax.

#### Scenario: New function searchable at once
- **WHEN** an agent saves a new Rust function while its project's compile is stale
- **THEN** a search finds the function within seconds, its calls are `placement_pending`, and the read's state is
  `indexing`

#### Scenario: Placement follows the compile
- **WHEN** the fresh compile lands
- **THEN** the placement pass re-parses the file and its calls are placed by the compiler

#### Scenario: A scan still waits
- **WHEN** a scan (not live) parses a file whose compile is stale
- **THEN** the parse waits for the compile and the file is parsed once
