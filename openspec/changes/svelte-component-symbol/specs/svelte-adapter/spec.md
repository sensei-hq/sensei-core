# svelte-component-symbol

A `.svelte` file's own symbol, findable as the component itself.

## Component symbol

**WHEN** the Svelte adapter reads a `.svelte` file, **THEN** the
file's own symbol (symbols[0], FQN unchanged) has
`kind = Function`, `name` = the file's module name,
`visibility = Public`, and a whole-file span. **WHEN** the component
has no script block, **THEN** this remains the only symbol — a
component with no script is still a component. Script-declared
symbols, markup uses, and import references are unchanged.
Non-Svelte adapters are untouched (`file_module` still serves
them).
