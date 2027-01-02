//! Go — identity rules and the grammar the ladder climbs.
//!
//! The walk is in [`walk`]; this file owns what a Go name MEANS, which is
//! R7's split.
//!
//! # A directory is the package; an import path is its name
//!
//! Go's one departure from every other language here: `package store`
//! declares a NAME, and the name is not the identity — two directories may
//! both declare `package store` and they are different packages with
//! different symbols. The import path (`example.com/app/internal/store`)
//! is the identity, and relative to the module root it is exactly the
//! directory the file sits in. So:
//!
//! - `<package>` is the scan's package (the module root's name), as for
//!   Kotlin's tests;
//! - `<module>` is [`GoAdapter::module_path`] — the file's directory
//!   relative to the module root, `/`-joined, the import-path shape minus
//!   the module's own prefix;
//! - the DECLARED package name is read (it must match the directory's
//!   files, which is the compiler's business, not the walk's) but never
//!   minted into an identity.
//!
//! # Receivers are the container
//!
//! A method is not inside its type's braces — `func (r *Repo) Find(…)` sits
//! beside the type, not in it. The receiver's base type is therefore the
//! method's container PATH (`Repo.Find`), the same rule every language
//! here that nests members under a type name follows, reached from the
//! receiver rather than from a body.
//!
//! # Exportedness is visibility
//!
//! An identifier beginning with an uppercase letter is exported — public
//! beyond its package; anything else is package-private. That is a
//! spelling rule the language itself enforces, so `Public`/`Private` read
//! straight off the first letter, per name, never per declaration block.
//!
//! # Embeddings
//!
//! An interface embedding another interface (`type R interface { Reader }`)
//! is a stated relation and is filed `Extends`. A struct embedding a type
//! is a promoted FIELD — a real, addressable slot — and is filed as one;
//! Go states no inheritance between structs, and neither does this walk.
//!
//! # No overloading, ever
//!
//! One name per package (methods: one per receiver type). Signatures are
//! recorded for reading, never minted into identities, because there is
//! nothing to disambiguate.

use std::sync::LazyLock;

use super::{LanguageAdapter, Source, TypeHomes};
use crate::resolve::Grammar;
use sensei_model::model::code_graph::facts::{FileFacts, Fqn, Language};
use sensei_model::model::code_graph::fqn::{self, Form, FqnError, Reach, Segment};

mod walk;

/// The names Go predeclares in every file with no import, as
/// `(name, package, path)`. Deliberately the short list a body actually
/// writes; every name missing from it is a ladder miss the histogram
/// reports (`NoImportInScope`) rather than a wrong edge.
const PRELUDE: &[(&str, &str, &str)] = &[
    ("any", "builtin", "any"),
    ("bool", "builtin", "bool"),
    ("byte", "builtin", "byte"),
    ("comparable", "builtin", "comparable"),
    ("complex64", "builtin", "complex64"),
    ("complex128", "builtin", "complex128"),
    ("error", "builtin", "error"),
    ("float32", "builtin", "float32"),
    ("float64", "builtin", "float64"),
    ("int", "builtin", "int"),
    ("int8", "builtin", "int8"),
    ("int16", "builtin", "int16"),
    ("int32", "builtin", "int32"),
    ("int64", "builtin", "int64"),
    ("rune", "builtin", "rune"),
    ("string", "builtin", "string"),
    ("uint", "builtin", "uint"),
    ("uint8", "builtin", "uint8"),
    ("uint16", "builtin", "uint16"),
    ("uint32", "builtin", "uint32"),
    ("uint64", "builtin", "uint64"),
    ("uintptr", "builtin", "uintptr"),
];

/// Builtin functions: a call to one names no declaration in any scan.
const PLUMBING: &[&str] = &[
    "append", "cap", "clear", "close", "complex", "copy", "delete", "imag", "len", "make", "max",
    "min", "new", "panic", "print", "println", "real", "recover",
];

/// Whether a use site's spelling NAMES a type rather than a value.
///
/// Go's convention is exported-types-PascalCase, unexported-camelCase — a
/// convention is a lint, not a rule (a type may be named `db`), so this
/// answers only what the grammar makes certain and leaves the rest to the
/// ladder. Same answer as Kotlin's, for the same reason.
fn names_a_type(_raw: &str) -> bool {
    false
}

pub static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| Grammar {
    language: Language::Go,
    // `pkg.Name` — a selector joins a package (or value) to a name.
    path_separator: ".",
    // Import paths are `/`-joined, and the module segment speaks the same
    // shape minus the module prefix.
    module_separator: "/",
    // EMPTY. An import is an absolute import path; there is no `crate::`,
    // no `./` — a relative import is not legal Go.
    roots: &[],
    module_segment: crate::lang::common::already_a_module_segment,
    relative_depth_prefix: None,
    names_the_binding: None,
    wildcard: None,
    paths_name_packages: true,
    relative_to_directory: false,
    names_a_type,
    prelude: PRELUDE,
    plumbing: PLUMBING,
});

/// The segment a Go type expression NAMES.
///
/// `*Repo` names `Repo`; `[]*Repo` names `Repo`; `map[string]*Repo` names
/// `Repo`; `store.Repo` names `Repo`; `Repo[P]` names `Repo` (the argument
/// is a separate use site the walk emits separately).
pub(super) fn type_segment(raw: &str) -> Result<String, FqnError> {
    let mut s = raw.trim();
    // Peel the wrappers that do not rename the type they wrap.
    loop {
        s = s.trim();
        if let Some(rest) = s.strip_prefix('*') {
            s = rest;
        } else if let Some(rest) = s.strip_prefix("[]") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('[') {
            // `[N]T` — skip to the closing bracket.
            match rest.find(']') {
                Some(i) => s = &rest[i + 1..],
                None => break,
            }
        } else if let Some(rest) = s.strip_prefix("map[") {
            match rest.find(']') {
                Some(i) => s = &rest[i + 1..],
                None => break,
            }
        } else if let Some(rest) = s.strip_prefix("chan ") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix("<-chan ") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix("chan<- ") {
            s = rest;
        } else {
            break;
        }
    }
    // A function type names no type at all.
    if s.starts_with("func") {
        return Err(FqnError::EmptySegment { segment: Segment::Type });
    }
    // Generic instantiation names its base.
    let bare = s.split_once('[').map_or(s, |(head, _)| head).trim();
    // `example.com/app/store.Repo` at a use site names `Repo`.
    let last = bare.rsplit('.').next().unwrap_or(bare).trim();
    if last.is_empty() {
        return Err(FqnError::EmptySegment { segment: Segment::Type });
    }
    Ok(last.to_string())
}

/// Go, from `.go` only — Go has exactly one source extension.
pub struct GoAdapter;

impl LanguageAdapter for GoAdapter {
    fn language(&self) -> Language {
        Language::Go
    }

    fn descriptor(&self) -> &'static sensei_model::model::code_graph::adapters::Descriptor {
        &sensei_model::model::code_graph::adapters::GO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn read(&self, source: &Source<'_>, types: &TypeHomes) -> Result<FileFacts, super::ReadError> {
        walk::read(source, types)
    }

    fn file_fqn(&self, package: &str, module: &str, path: &str) -> Result<Fqn, FqnError> {
        let stem = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".go");
        // A `_test.go` file declares the same package (or its `_test`
        // sibling) — the stem is still the file's own name.
        fqn::define(&Form::Item {
            lang: Language::Go,
            package,
            module,
            name: stem,
            reach: Reach::Mod,
        })
    }

    /// The file's directory relative to the module root — its import path
    /// minus the module prefix. A file AT the root has module `""`.
    fn module_path(&self, file: &str, package_root: &str) -> String {
        let segments_of = |path: &str| -> Vec<String> {
            std::path::Path::new(path)
                .components()
                .filter_map(|c| c.as_os_str().to_str())
                .filter(|s| !s.is_empty() && *s != ".")
                .map(str::to_string)
                .collect()
        };
        let root = segments_of(package_root);
        let mut segments = segments_of(file);
        if segments.starts_with(&root) {
            segments.drain(..root.len());
        }
        // Drop the file segment itself; what remains is the directory.
        segments.pop();
        segments.join("/")
    }

    fn type_segment(&self, raw: &str) -> Result<String, FqnError> {
        type_segment(raw)
    }

    /// Moving a file between directories MOVES its package — Go identity
    /// is the import path, and the path is the directory.
    fn rename_remints_identity(&self, from: &str, to: &str, package_root: &str) -> bool {
        self.module_path(from, package_root) != self.module_path(to, package_root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_model::model::code_graph::facts::SymbolKind;

    fn read(package: &str, module: &str, path: &str, text: &str) -> FileFacts {
        let source = Source { package, module, path, text };
        walk::read(&source, &TypeHomes::unknown()).expect("go walk reads the fixture")
    }

    fn kind_of<'a>(
        facts: &'a FileFacts,
        name: &str,
    ) -> Option<&'a sensei_model::model::code_graph::facts::Symbol> {
        facts.symbols.iter().find(|s| s.name == name)
    }

    #[test]
    fn module_path_is_the_relative_directory() {
        let a = GoAdapter;
        assert_eq!(a.module_path("/repo/internal/store/db.go", "/repo"), "internal/store");
        assert_eq!(a.module_path("/repo/main.go", "/repo"), "");
        assert_eq!(a.module_path("internal/store/db.go", "."), "internal/store");
    }

    #[test]
    fn renaming_across_directories_remints_identity_only() {
        let a = GoAdapter;
        assert!(a.rename_remints_identity("/r/pkg/a.go", "/r/other/a.go", "/r"));
        assert!(!a.rename_remints_identity("/r/pkg/a.go", "/r/pkg/b.go", "/r"));
    }

    #[test]
    fn two_directories_declaring_one_package_name_mint_distinct_identities() {
        // Go allows `package store` in two directories; they are different
        // packages. The declared name must never be the whole identity.
        let text = "package store\n\ntype Repo struct{ ID int }\n";
        let one = read("app", "internal/store", "internal/store/repo.go", text);
        let two = read("app", "pkg/store", "pkg/store/repo.go", text);
        let fqn_one = kind_of(&one, "Repo").expect("Repo declared").fqn.as_str();
        let fqn_two = kind_of(&two, "Repo").expect("Repo declared").fqn.as_str();
        assert_ne!(fqn_one, fqn_two, "same declared package, different directories");
        assert!(fqn_one.contains("internal/store"), "{fqn_one}");
        assert!(fqn_two.contains("pkg/store"), "{fqn_two}");
    }

    #[test]
    fn a_receiver_method_is_minted_under_its_receiver_type() {
        let text = "package store\n\ntype Repo struct{}\n\nfunc (r *Repo) Find(id int) bool { return true }\n";
        let facts = read("app", "internal/store", "internal/store/repo.go", text);
        let find = kind_of(&facts, "Find").expect("method declared");
        assert_eq!(find.kind, SymbolKind::Method);
        assert!(find.fqn.as_str().contains("Repo"), "{}", find.fqn.as_str());
        assert!(find.fqn.as_str().contains("Find"), "{}", find.fqn.as_str());
    }

    #[test]
    fn exported_names_are_public_unexported_are_private() {
        use sensei_model::model::code_graph::facts::Visibility;
        let text = "package store\n\ntype Repo struct{}\n\ntype cache struct{}\n\nfunc Open() {}\n\nfunc open() {}\n";
        let facts = read("app", "internal/store", "internal/store/repo.go", text);
        assert_eq!(kind_of(&facts, "Repo").unwrap().visibility, Visibility::Public);
        assert_eq!(kind_of(&facts, "cache").unwrap().visibility, Visibility::Private);
        assert_eq!(kind_of(&facts, "Open").unwrap().visibility, Visibility::Public);
        assert_eq!(kind_of(&facts, "open").unwrap().visibility, Visibility::Private);
    }

    #[test]
    fn an_import_binds_its_package_path() {
        use sensei_model::model::code_graph::facts::Binding;
        let text = "package store\n\nimport (\n\t\"fmt\"\n\t\"example.com/app/internal/log\"\n\tl \"os\"\n)\n";
        let facts = read("app", "internal/store", "internal/store/repo.go", text);
        let paths: Vec<&str> = facts.imports.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&"fmt"), "{paths:?}");
        assert!(paths.contains(&"example.com/app/internal/log"), "{paths:?}");
        assert!(
            facts.imports.iter().any(|i| matches!(&i.binds, Binding::Name(n) if n == "l")),
            "alias import binds the alias: {:?}",
            facts.imports
        );
    }

    #[test]
    fn an_interface_embedding_another_is_an_extends_relation() {
        use sensei_model::model::code_graph::facts::RelationKind;
        let text = "package store\n\nimport \"io\"\n\ntype ReadWriter interface {\n\tio.Reader\n\tio.Writer\n}\n";
        let facts = read("app", "internal/store", "internal/store/rw.go", text);
        let extends = facts.relations.iter().filter(|r| r.kind == RelationKind::Extends).count();
        assert_eq!(extends, 2, "both embedded interfaces: {:?}", facts.relations);
    }

    #[test]
    fn type_segment_names_the_wrapped_type() {
        assert_eq!(type_segment("*Repo").unwrap(), "Repo");
        assert_eq!(type_segment("[]*Repo").unwrap(), "Repo");
        assert_eq!(type_segment("map[string]*Repo").unwrap(), "Repo");
        assert_eq!(type_segment("store.Repo").unwrap(), "Repo");
        assert_eq!(type_segment("Repo[P]").unwrap(), "Repo");
        assert!(type_segment("func() error").is_err());
    }
}
