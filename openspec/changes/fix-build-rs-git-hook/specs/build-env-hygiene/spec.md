# build-env-hygiene

What the foundation build script guarantees about the git repository it reads.

## Repository selection

**WHEN** `sensei-foundation` is built with `GIT_DIR`, `GIT_INDEX_FILE`, `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY`, or `GIT_COMMON_DIR` set in the environment (as inside a git hook), **THEN** the build script's git calls still list the core checkout's own `database/` files: the schema is embedded successfully, no "no schema files found" panic occurs, and the emitted `cargo:rerun-if-changed` names the core's own index.
