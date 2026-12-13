# schema-ref-resolver

A schema reference that cannot be placed at write time is recorded,
not dropped, and a post-scan pass settles it once its target exists
in the same folder. References whose targets are never described
remain pending and are reported — never guessed, never placed across
folders. Rewriting an object replaces its pendings rather than
duplicating them.
