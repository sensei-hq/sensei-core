# library-lookup

How a library reference (`uuid`, `ecosystem:name`, or bare name)
resolves to a library id, and how ambiguity is reported. The store
resolver is `PgStore::library_id_for`; the five read wrappers
(`get_library_pages`, `get_library_docs`, `list_library_skills`,
`get_library_skill`, `list_library_agents`) propagate its error.

## Typed ambiguity

**WHEN** a bare name is held by libraries in two or more ecosystems
(no ecosystem qualifier), **THEN** resolution fails with
`LibraryLookupError::Ambiguous { name, ecosystems }` — ecosystems
sorted, message identical to today's: `'{name}' is a library in
{ecosystems} — name one, as {first}:{name}`. **WHEN** the reference
is ecosystem-qualified, an id, or held by exactly one ecosystem,
**THEN** resolution behaves exactly as today (qualified miss →
`Ok(None)`, genuine miss → `Ok(None)`). **WHEN** the lookup itself
fails (database), **THEN** the error is `LibraryLookupError::Db`
carrying today's message text. Every current `String`-error caller
keeps working through `From<LibraryLookupError> for String`
(display text unchanged), so engine/internal callers that only log
or propagate the message see no behaviour change; only callers that
match on the variant (the sensei HTTP handlers) change behaviour.
