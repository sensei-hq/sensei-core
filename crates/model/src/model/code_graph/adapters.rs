//! What a reader below the indexer may know about each language adapter: its
//! name and the extensions it claims. The adapters in [`crate::indexer::lang`]
//! read their own entry, so this is the one place those facts are written.

/// A language adapter's static facts.
#[derive(Debug)]
pub struct Descriptor {
    /// A stable name for the adapter, for a report a person reads and for
    /// `nodes.language`. Three adapters share one `Language`; their names differ.
    pub name: &'static str,
    /// The file extensions the adapter claims, WITH the leading dot.
    pub extensions: &'static [&'static str],
}

pub static RUST: Descriptor = Descriptor { name: "rust", extensions: &[".rs"] };
pub static JAVA: Descriptor = Descriptor { name: "java", extensions: &[".java"] };
/// `.c` and `.h` ONLY. See `indexer::lang::c`'s module header for why `.cpp`, `.hpp` and
/// `.cc` are not here.
pub static C: Descriptor = Descriptor { name: "c", extensions: &[".c", ".h"] };
pub static CSHARP: Descriptor = Descriptor { name: "csharp", extensions: &[".cs"] };
pub static KOTLIN: Descriptor = Descriptor { name: "kotlin", extensions: &[".kt", ".kts"] };
/// `.go` ONLY — Go has one source extension, test files included (`x_test.go`
/// declares package `x` or `x_test` over the same directory identity).
pub static GO: Descriptor = Descriptor { name: "go", extensions: &[".go"] };
pub static PHP: Descriptor = Descriptor { name: "php", extensions: &[".php"] };
pub static SQL: Descriptor = Descriptor { name: "sql", extensions: &[".sql", ".ddl"] };
/// `.pyi` is a STUB for the module of the same name, so it shares that
/// module's identity by sharing its path rule — `foo.pyi` and `foo.py` both
/// reduce to `foo`, which is the merge the type checker itself performs.
pub static PYTHON: Descriptor = Descriptor { name: "python", extensions: &[".py", ".pyi"] };
pub static TYPESCRIPT: Descriptor =
    Descriptor { name: "typescript", extensions: &[".ts", ".tsx", ".cts", ".mts"] };
pub static JAVASCRIPT: Descriptor =
    Descriptor { name: "javascript", extensions: &[".js", ".jsx", ".mjs", ".cjs"] };
pub static SVELTE: Descriptor = Descriptor { name: "svelte", extensions: &[".svelte"] };
pub static VUE: Descriptor = Descriptor { name: "vue", extensions: &[".vue"] };
/// `.mdx` shares the markdown adapter: an MDX file's prose is markdown with
/// components the walk does not read, and its headings and mentions are the
/// same facts.
pub static MARKDOWN: Descriptor = Descriptor { name: "markdown", extensions: &[".md", ".mdx"] };

/// Every adapter's descriptor, in the order `indexer::lang::all_adapters` lists
/// the adapters.
pub static DESCRIPTORS: &[&Descriptor] = &[
    &RUST,
    &JAVA,
    &C,
    &CSHARP,
    &KOTLIN,
    &PHP,
    &SQL,
    &PYTHON,
    &TYPESCRIPT,
    &JAVASCRIPT,
    &SVELTE,
    &VUE,
    &MARKDOWN,
    &GO,
];

/// The descriptor whose adapter claims `ext` (WITH the leading dot), if any.
pub fn descriptor_for_ext(ext: &str) -> Option<&'static Descriptor> {
    DESCRIPTORS.iter().copied().find(|d| d.extensions.contains(&ext))
}
