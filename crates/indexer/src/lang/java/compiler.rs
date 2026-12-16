//! The Java adapter's compiler step (issue #24): Sourcegraph's
//! `scip-java`, launched through coursier from the engines directory,
//! read through [`crate::lang::compiler`] like rust-analyzer and the
//! TypeScript checker. Spiked 2026-12-16: indexes a Maven project and
//! resolves first-party calls; Gradle projects are unspiked and the
//! manifest gate (`pom.xml`) never offers them.

use crate::lang::compiler::{CompilerEngine, CompilerIndex, Declarations, Invocation};
use sensei_model::model::code_graph::facts::{Fqn, Reason};
use sensei_model::model::code_graph::fqn::{self, Form};

/// The scip-java coordinates `compile` launches (pinned: an engine
/// upgrade is a reviewable one-line change, never a floating fetch).
const SCIP_JAVA_COORD: &str = "com.sourcegraph:scip-java_2.13:0.11.0";
const SCIP_JAVA_MAIN: &str = "com.sourcegraph.scip_java.ScipJava";

/// scip-java, as the Java adapter declares it.
pub struct JavaEngine;

pub static JAVA_ENGINE: JavaEngine = JavaEngine;

impl CompilerEngine for JavaEngine {
    /// Maven only: the spike proved `pom.xml` projects; a Gradle
    /// project's `build.gradle` is a manifest this engine never
    /// claims, so Gradle packages stay uncompiled (ladder-placed).
    fn manifest(&self) -> &'static str {
        "pom.xml"
    }

    /// A package is its own project: the `pom.xml` sits beside it.
    fn locate(&self, package_dir: &str) -> Invocation {
        Invocation { program: "pwd".into(), args: vec![], cwd: package_dir.to_string() }
    }

    fn project_root(&self, located: &str) -> Option<String> {
        let root = located.trim();
        (!root.is_empty()).then(|| root.to_string())
    }

    /// The coursier launcher bootstrap installs into the engines
    /// directory; that path is the program whether or not it exists
    /// yet (a missing launcher fails the compile loudly as NOT
    /// COMPILED, never a silent ladder fallback). No filesystem probe
    /// here: locating is path arithmetic, like the TS engine's.
    fn locate_compiler(&self, project_root: &str) -> Invocation {
        Invocation {
            program: sensei_foundation::engines_dir().join("cs").to_string_lossy().into_owned(),
            args: vec![],
            cwd: project_root.to_string(),
        }
    }

    fn sources(&self) -> &'static [&'static str] {
        &["java"]
    }

    /// One configuration: scip-java reads the project's own `pom.xml`.
    fn configs(&self) -> &'static [&'static str] {
        &["{}"]
    }

    fn compile(
        &self,
        compiler: &str,
        project_root: &str,
        output: &str,
        _config: &str,
    ) -> Invocation {
        Invocation {
            program: compiler.to_string(),
            args: vec![
                "launch".into(),
                SCIP_JAVA_COORD.into(),
                "-M".into(),
                SCIP_JAVA_MAIN.into(),
                "--".into(),
                "index".into(),
                format!("--output={output}"),
                ".".into(),
            ],
            cwd: project_root.to_string(),
        }
    }

    /// Nothing is claimed here yet: a lambda/method-reference invoked
    /// where written is rare in Java call sites the walk records, and
    /// claiming a kind we have not measured would drop real edges.
    fn anonymous_callee(&self, _node_kind: &str) -> bool {
        false
    }

    fn dynamic_callee(&self, _node_kind: &str) -> bool {
        false
    }

    fn expression(&self, _node_kind: &str) -> bool {
        false
    }

    /// A symbol the project DEFINES is the declaration the walk mints
    /// at that place; anything else is a library, named and never
    /// opened — the Rust engine's rule.
    fn target(
        &self,
        symbol: &str,
        index: &CompilerIndex,
        declarations: &dyn Declarations,
    ) -> Result<Fqn, Reason> {
        match index.definition_of(symbol) {
            Some(definition) => {
                let name = declared_name(symbol)?;
                declarations.declared_at(&definition.path, definition.line, &name)
            }
            None => library_target(symbol),
        }
    }
}

/// A SemanticDB symbol split for naming: `(package token, qualified
/// name)`. The shape is `semanticdb <manager> <package> <version>
/// <qualified>` — the qualified name never holds a space, so it is
/// the last token; anything not SemanticDB is not ours to name.
fn parse_semanticdb(symbol: &str) -> Result<(&str, &str), Reason> {
    let mut parts = symbol.split_whitespace();
    if parts.next() != Some("semanticdb") {
        return Err(Reason::SymbolUnnamed);
    }
    let _manager = parts.next().ok_or(Reason::SymbolUnnamed)?;
    let package = parts.next().ok_or(Reason::SymbolUnnamed)?;
    let qual = symbol.split_whitespace().last().ok_or(Reason::SymbolUnnamed)?;
    if qual == package {
        return Err(Reason::SymbolUnnamed);
    }
    Ok((package, qual))
}

/// The simple type name in a qualified type (`bar/Circle` → `Circle`).
fn type_simple_name(type_part: &str) -> &str {
    type_part.rsplit('/').next().unwrap_or(type_part)
}

/// The member's own name as the walk mints it: signature stripped
/// (`area().` → `area`), `<init>` read as the type (the walk names a
/// constructor after its type), empty meaning the type itself.
fn member_name(type_part: &str, member_part: &str) -> String {
    let member = member_part.trim_end_matches('.');
    let member = member.split('(').next().unwrap_or(member).trim_matches('`');
    if member.is_empty() || member.starts_with('<') {
        type_simple_name(type_part).to_string()
    } else {
        member.to_string()
    }
}

/// The name a symbol declares: its member, or its type.
fn declared_name(symbol: &str) -> Result<String, Reason> {
    let (_, qual) = parse_semanticdb(symbol)?;
    match qual.rsplit_once('#') {
        Some((ty, member)) => Ok(member_name(ty, member)),
        None => Ok(type_simple_name(qual.trim_end_matches('.')).to_string()),
    }
}

/// A library symbol rendered as a lib node: package from the
/// symbol's package token's last segment, member as a `::` path.
fn library_target(symbol: &str) -> Result<Fqn, Reason> {
    let (package_token, qual) = parse_semanticdb(symbol)?;
    let package = package_token.rsplit('/').next().unwrap_or(package_token);
    let rendered = match qual.rsplit_once('#') {
        Some((ty, member)) => {
            let ty_rendered = ty.replace('/', "::");
            let name = member_name(ty, member);
            let ty_simple = type_simple_name(ty);
            if name == ty_simple && member.trim_end_matches('.').is_empty() {
                ty_rendered
            } else {
                format!("{ty_rendered}::{name}")
            }
        }
        None => qual.trim_end_matches('.').replace('/', "::"),
    };
    if package.is_empty() || rendered.is_empty() {
        return Err(Reason::SymbolUnnamed);
    }
    fqn::refer(&Form::Lib { package, member: &rendered }).map_err(|_| Reason::SymbolUnnamed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensei_model::model::code_graph::fqn::{self, Form};

    /// A `declared_at` question: path, line, name.
    type Question = (String, u32, String);

    struct Asked(std::sync::Mutex<Vec<Question>>);

    impl Declarations for Asked {
        fn declared_at(&self, path: &str, line: u32, name: &str) -> Result<Fqn, Reason> {
            self.0.lock().unwrap().push((path.into(), line, name.into()));
            fqn::refer(&Form::Lib { package: "asked", member: name })
                .map_err(|_| Reason::SymbolUnnamed)
        }
    }

    fn asked() -> Asked {
        Asked(std::sync::Mutex::new(Vec::new()))
    }

    /// An index holding one definition: `symbol` declared in `path` at
    /// 1-based `line` (SCIP ranges are 0-based; the reader converts).
    fn index_with_definition(symbol: &str, path: &str, line_1based: u32) -> CompilerIndex {
        let mut doc = scip::types::Document::new();
        doc.relative_path = path.to_string();
        let mut occ = scip::types::Occurrence::new();
        occ.symbol = symbol.to_string();
        occ.range = vec![(line_1based - 1) as i32, 0, (line_1based - 1) as i32, 4];
        occ.symbol_roles = 1; // DEFINITION
        doc.occurrences.push(occ);
        let mut index = scip::types::Index::new();
        index.documents.push(doc);
        CompilerIndex::from_index(&index)
    }

    fn lib(package: &str, member: &str) -> Fqn {
        fqn::refer(&Form::Lib { package, member }).unwrap()
    }

    #[test]
    fn a_defined_method_symbol_is_the_declaration_at_its_place() {
        let symbol = "semanticdb maven maven/bar/bar 1 bar/Circle#area().";
        let index = index_with_definition(symbol, "src/main/java/bar/Circle.java", 12);
        let ask = asked();
        let got = JAVA_ENGINE.target(symbol, &index, &ask);
        assert_eq!(got, Ok(lib("asked", "area")));
        assert_eq!(
            ask.0.into_inner().unwrap(),
            vec![("src/main/java/bar/Circle.java".to_string(), 12, "area".to_string())]
        );
    }

    #[test]
    fn a_defined_type_symbol_names_the_type() {
        let symbol = "semanticdb maven maven/bar/bar 1 bar/Circle#";
        let index = index_with_definition(symbol, "src/main/java/bar/Circle.java", 3);
        let ask = asked();
        let got = JAVA_ENGINE.target(symbol, &index, &ask);
        assert_eq!(got, Ok(lib("asked", "Circle")));
        assert_eq!(ask.0.into_inner().unwrap()[0].2, "Circle");
    }

    #[test]
    fn a_defined_field_symbol_names_the_field() {
        let symbol = "semanticdb maven maven/bar/bar 1 bar/Circle#radius.";
        let index = index_with_definition(symbol, "src/main/java/bar/Circle.java", 5);
        let ask = asked();
        let got = JAVA_ENGINE.target(symbol, &index, &ask);
        assert_eq!(got, Ok(lib("asked", "radius")));
    }

    #[test]
    fn a_constructor_symbol_names_its_type_like_the_walk_does() {
        let symbol = "semanticdb maven maven/bar/bar 1 bar/Circle#`<init>`().";
        let index = index_with_definition(symbol, "src/main/java/bar/Circle.java", 7);
        let ask = asked();
        let got = JAVA_ENGINE.target(symbol, &index, &ask);
        assert_eq!(got, Ok(lib("asked", "Circle")));
    }

    #[test]
    fn a_library_symbol_is_named_never_opened() {
        let index = CompilerIndex::from_index(&scip::types::Index::new());
        let ask = asked();
        let got = JAVA_ENGINE.target(
            "semanticdb maven jdk 27 java/lang/String#toString().",
            &index,
            &ask,
        );
        assert_eq!(got, Ok(lib("jdk", "java::lang::String::toString")));
    }

    #[test]
    fn a_foreign_scheme_is_unnamed_not_guessed() {
        let index = CompilerIndex::from_index(&scip::types::Index::new());
        let ask = asked();
        let got = JAVA_ENGINE.target("rust-analyzer cargo core x", &index, &ask);
        assert_eq!(got, Err(Reason::SymbolUnnamed));
    }

    /// End-to-end: the engine's own compile invocation over a real
    /// Maven project produces a SCIP index whose definitions the
    /// reader resolves. Needs the coursier launcher in the engines
    /// directory and a JDK; absent either, this passes vacuously —
    /// the placement floor is where a missing engine fails loudly.
    #[test]
    #[ignore = "needs coursier (engines_dir/cs) and a JDK; run with --ignored"]
    fn the_engine_compiles_a_maven_project() {
        let cs = sensei_foundation::engines_dir().join("cs");
        if !cs.is_file() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let write = |rel: &str, body: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
        };
        write(
            "pom.xml",
            "<project><modelVersion>4.0.0</modelVersion><groupId>bar</groupId>\
             <artifactId>bar</artifactId><version>1</version><properties>\
             <maven.compiler.source>17</maven.compiler.source>\
             <maven.compiler.target>17</maven.compiler.target></properties></project>",
        );
        write(
            "src/main/java/bar/Shape.java",
            "package bar; public interface Shape { double area(); }",
        );
        write(
            "src/main/java/bar/Circle.java",
            "package bar; public class Circle implements Shape { \
             public double area() { return 1.0; } }",
        );

        let inv = JAVA_ENGINE.compile(
            &cs.to_string_lossy(),
            &root.to_string_lossy(),
            &root.join("index.scip").to_string_lossy(),
            "{}",
        );
        let out = std::process::Command::new(&inv.program)
            .args(&inv.args)
            .current_dir(&inv.cwd)
            .output()
            .expect("coursier runs");
        assert!(out.status.success(), "scip-java failed: {}", String::from_utf8_lossy(&out.stderr));

        let bytes = std::fs::read(root.join("index.scip")).expect("index written");
        let index = CompilerIndex::from_bytes(&bytes).expect("index parses");
        assert!(index.covers("src/main/java/bar/Circle.java"), "circle covered");
        let def = index
            .definition_of("semanticdb maven maven/bar/bar 1 bar/Circle#area().")
            .expect("area definition recorded");
        assert_eq!(def.path, "src/main/java/bar/Circle.java");
    }

    #[test]
    fn the_engine_declares_pom_and_java_sources() {
        assert_eq!(JAVA_ENGINE.manifest(), "pom.xml");
        assert_eq!(JAVA_ENGINE.sources(), &["java"]);
        let inv = JAVA_ENGINE.compile("/engines/cs", "/proj", "/tmp/out.scip", "{}");
        assert_eq!(inv.program, "/engines/cs");
        assert!(inv.args.iter().any(|a| a == SCIP_JAVA_COORD), "{:?}", inv.args);
        assert!(inv.args.iter().any(|a| a.starts_with("--output=")), "{:?}", inv.args);
    }
}
