//! The C# walk — one pass, every declaration and every use site (R1, R2).
//!
//! Java's walk, with four differences the language forces. The shape is
//! deliberately the same: a second structure for a language this close to Java
//! would be two places to fix one bug.
//!
//! # The file states its own namespace
//!
//! `namespace Contoso.Policy.Services` is authoritative over anything a directory
//! suggests, so this walk reads it and reports it back in [`FileFacts::package`]
//! rather than echoing what it was handed. TWO spellings, and both are read: the
//! block form, which nests, and C# 10's file-scoped `namespace X;`, which
//! applies to everything after it.
//!
//! # Properties are declarations, not fields
//!
//! `public int Count { get; set; }` is reached like a field and is CODE. The
//! fact vocabulary carries [`SymbolKind::Property`] for exactly this, and filing
//! one as a field would lose the distinction A5 measures.
//!
//! # Partial types are ONE type
//!
//! `partial class Order` may be declared across several files of a namespace and
//! every part is the same type. They mint one identity, which is correct — and
//! the A7 measurement must not read it as a collision, because it is the
//! language's own answer rather than two declarations fighting over a name.
//!
//! # The two rules built in from the start
//!
//! Every language in this tree has needed both, each discovered by measurement
//! after the fact. They are here from the first line instead:
//!
//! 1. A container is a PATH — `Outer.Inner`, which is also C#'s own spelling.
//! 2. A body does not declare members of the type enclosing it — a local in a
//!    method is not a field of the class.

use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::Node;

use super::super::{Home, ReadError, Source, TypeHomes};
use sensei_model::model::code_graph::facts::{
    Binding, CallArg, CallSite, DeclaredType, Evidence, FileFacts, Fqn, Import, ImportOrigin,
    Language, Param, Reason, Receiver, RefKind, Reference, Relation, RelationKind, Resolution,
    Rung, Span, Symbol, SymbolKind, Visibility,
};
use sensei_model::model::code_graph::fqn::{self, Form, FqnError, Reach};

/// Read one C# file.
pub fn read(source: &Source<'_>, types: &TypeHomes) -> Result<FileFacts, ReadError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .map_err(|e| ReadError::GrammarUnavailable(e.to_string()))?;
    let tree = parser.parse(source.text, None).ok_or(ReadError::NotParsed)?;
    let root = tree.root_node();

    let declared = declared_namespace(source.text, root);
    let package = declared.as_deref().unwrap_or(source.package);

    let stem = source.path.rsplit('/').next().unwrap_or(source.path).trim_end_matches(".cs");
    let file = fqn::define(&Form::Item {
        lang: Language::CSharp,
        package,
        module: "",
        name: stem,
        reach: Reach::Mod,
    })
    .map_err(ReadError::NoFileIdentity)?;

    let mut walk = Walk {
        src: source.text,
        package,
        types,
        symbols: Vec::new(),
        references: Vec::new(),
        relations: Vec::new(),
        imports: Vec::new(),
        calls: Vec::new(),
    };
    walk.usings_of(root);
    let its_own = file.clone();
    let scope = Scope {
        from: file,
        container: Container::File,
        locals: BTreeMap::new(),
        overloaded: BTreeSet::new(),
        fn_depth: 0,
        container_at: 0,
        condition: None,
    };
    walk.children(&scope, root);

    // THE FILE DECLARES ITS OWN MODULE, so a top-level type hangs off something
    // and `nodes.parent_id` has a value for one.
    //
    // No import reference goes with it: every `using` names a NAMESPACE, and a
    // namespace is not a file this scan can point at.
    walk.symbols.insert(0, super::super::common::file_module(its_own, stem, source.text));

    Ok(FileFacts {
        language: Language::CSharp,
        package: package.to_string(),
        // EMPTY, always — the namespace is the whole of where a declaration
        // lives. See this module's sibling for why a second segment derived from
        // the directory would be one the source never wrote.
        module: String::new(),
        path: source.path.to_string(),
        symbols: walk.symbols,
        references: walk.references,
        relations: walk.relations,
        imports: walk.imports,
        schema: Vec::new(),
        calls: walk.calls,
    })
}

/// The namespace this file declares, in either spelling.
///
/// The FIRST one, because a file with several block namespaces has no single
/// answer and the first is the one its types are most likely under. A file with
/// none is in the global namespace, which is legal and rare, and the caller's
/// fallback covers it.
fn declared_namespace(src: &str, root: Node<'_>) -> Option<String> {
    fn find(src: &str, node: Node<'_>) -> Option<String> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(child.kind(), "namespace_declaration" | "file_scoped_namespace_declaration")
                && let Some(name) = child.child_by_field_name("name")
            {
                return Some(src[name.byte_range()].to_string());
            }
        }
        None
    }
    find(src, root)
}

/// A C# escape sequence as the character it stands for; an unknown one stays
/// as written rather than becoming a guess.
fn unescape(seq: &str) -> String {
    match seq {
        "\\\"" => "\"".into(),
        "\\'" => "'".into(),
        "\\\\" => "\\".into(),
        "\\0" => "\0".into(),
        "\\n" => "\n".into(),
        "\\r" => "\r".into(),
        "\\t" => "\t".into(),
        other => other.to_string(),
    }
}

fn span(node: Node<'_>) -> Span {
    let start = node.start_position();
    let end = node.end_position();
    Span {
        start_line: start.row as u32 + 1,
        start_col: start.column as u32 + 1,
        end_line: end.row as u32 + 1,
        end_col: end.column as u32 + 1,
    }
}

/// The method names a type body declares MORE THAN ONCE.
///
/// Whether a method is an overload is a property of its siblings and the walk
/// meets them one at a time, so the body is scanned once up front. Only the
/// body's OWN members count — a nested type's methods are its own overload set.
fn overloaded_in(src: &str, type_node: Node<'_>) -> BTreeSet<String> {
    let Some(body) = type_node.child_by_field_name("body") else { return BTreeSet::new() };
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    // DESCENDS THROUGH A PREPROCESSOR BLOCK. Two conditional bodies of one
    // method are siblings the source separated with `#if`, and scanning only
    // direct children never saw them as a set — so no split fired and they
    // collided. A NESTED TYPE is still its own overload set, so the descent
    // stops at one.
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "method_declaration" | "constructor_declaration" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        *seen.entry(src[name.byte_range()].to_string()).or_default() += 1;
                    }
                }
                k if k.starts_with("preproc_") => stack.push(child),
                _ => {}
            }
        }
    }
    seen.into_iter().filter(|(_, n)| *n > 1).map(|(name, _)| name).collect()
}

/// What a declaration is nested inside. C# nests types in types, so one kind is
/// enough — the same shape Java needs.
#[derive(Clone)]
enum Container {
    File,
    Type { name: String },
}

#[derive(Clone)]
struct Scope {
    /// The symbol a use site inside this scope belongs to.
    from: Fqn,
    container: Container,
    /// Name -> the type WRITTEN for it: fields, properties, parameters, locals.
    /// Never inferred — an entry here was read off a declaration.
    locals: BTreeMap<String, String>,
    /// The method names THIS type declares more than once.
    overloaded: BTreeSet<String>,
    /// How many method BODIES enclose this point.
    fn_depth: usize,
    /// The [`Scope::fn_depth`] at which [`Scope::container`] was established.
    /// A body does not declare members of the type it sits in.
    container_at: usize,
    /// The preprocessor condition enclosing this point, if any.
    ///
    /// `#if SILVERLIGHT` and `#else` around two bodies of one method are two
    /// BODIES, both in the codebase and exactly one in any build — rust's `cfg`
    /// problem in C#'s syntax, and it takes rust's answer.
    condition: Option<String>,
}

struct Walk<'a> {
    src: &'a str,
    package: &'a str,
    types: &'a TypeHomes,
    symbols: Vec<Symbol>,
    references: Vec<Reference>,
    relations: Vec<Relation>,
    imports: Vec<Import>,
    calls: Vec<CallSite>,
}

impl<'a> Walk<'a> {
    fn text(&self, node: Node<'_>) -> &'a str {
        &self.src[node.byte_range()]
    }

    fn field_text(&self, node: Node<'_>, name: &str) -> Option<&'a str> {
        node.child_by_field_name(name).map(|c| self.text(c))
    }

    /// Mint the identity of a declaration in the current container.
    fn declare(&self, scope: &Scope, member: &str, reach: Reach) -> Result<Fqn, FqnError> {
        let lang = Language::CSharp;
        let package = self.package;
        // A BODY DOES NOT DECLARE MEMBERS OF THE TYPE IT SITS IN. A local
        // written inside a method is a local of that body; the class declares no
        // such thing and no use site can reach one through it.
        if scope.fn_depth > scope.container_at {
            return fqn::define(&Form::Item { lang, package, module: "", name: member, reach });
        }
        match &scope.container {
            Container::File => {
                fqn::define(&Form::Item { lang, package, module: "", name: member, reach })
            }
            Container::Type { name: ty } => {
                fqn::define(&Form::Member { lang, package, module: "", ty, member, reach })
            }
        }
    }

    /// Record that the enclosing type owns this declaration.
    fn owned_by_the_enclosing_type(&mut self, scope: &Scope, child: &Fqn, at: Span) {
        // Exactly one of the two, because both feed `nodes.parent_id` and a
        // child with two parents has none.
        let kind = match &scope.container {
            Container::Type { .. } => RelationKind::Owns,
            Container::File => RelationKind::Contains,
        };
        self.relations.push(Relation {
            kind,
            child: child.clone(),
            parent: Resolution::Resolved { fqn: scope.from.clone(), via: Rung::DeclaredHere },
            at,
        });
    }

    // ── usings ───────────────────────────────────────────────────────────────

    /// Every `using`, as an [`Import`] the ladder binds names through.
    ///
    /// EVERY ONE is reported external, naming the namespace it came from. A C#
    /// source file states nothing about which side of the boundary a name is on,
    /// and `Ladder::owned_by_this_scan` flips the ones this scan declares.
    ///
    /// THREE SHAPES, and they bind different things:
    ///   - `using System.Text;` brings every type of a NAMESPACE into scope,
    ///     which is a glob over that namespace rather than one name.
    ///   - `using static System.Math;` brings a TYPE'S MEMBERS into scope.
    ///   - `using Sb = System.Text.StringBuilder;` binds ONE name to one type.
    ///
    /// Collapsing them would make the plain form claim to import a type called
    /// `Text`, which no declaration anywhere mints.
    fn usings_of(&mut self, root: Node<'_>) {
        let mut found = Vec::new();
        collect(root, &mut found);
        fn collect<'n>(node: Node<'n>, out: &mut Vec<Node<'n>>) {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "using_directive" {
                    out.push(child);
                } else if matches!(
                    child.kind(),
                    "namespace_declaration"
                        | "file_scoped_namespace_declaration"
                        | "declaration_list"
                ) {
                    collect(child, out);
                }
            }
        }

        for child in found {
            let at = span(child);
            let raw = self.text(child);
            // `name` is the ALIAS, not the path. The grammar gives the target as
            // a `type` child in every form, and the field only appears when the
            // source wrote `using X = ...` — so reading the field as the path
            // recorded the alias for one form and nothing for the other two.
            let alias = child.child_by_field_name("name").map(|c| self.text(c));
            let mut cursor = child.walk();
            let names: Vec<&str> = child
                .children(&mut cursor)
                .filter(|c| {
                    matches!(c.kind(), "identifier" | "qualified_name" | "alias_qualified_name")
                })
                .map(|c| self.text(c))
                .collect();
            // The LAST one is the target: an alias form puts the alias first.
            let Some(target) = names.last().copied() else { continue };
            let (package, binds) = if raw.contains("static") {
                // `using static System.Math;` — the members of a TYPE.
                match target.rsplit_once('.') {
                    Some((head, last)) => (
                        head.to_string(),
                        Binding::MemberOf { local: last.to_string(), member: String::new() },
                    ),
                    None => (String::new(), Binding::Name(target.to_string())),
                }
            } else if let Some(alias) = alias {
                // `using Sb = System.Text.StringBuilder;` binds ONE name.
                match target.rsplit_once('.') {
                    Some((head, _)) => (head.to_string(), Binding::Name(alias.to_string())),
                    None => (String::new(), Binding::Name(alias.to_string())),
                }
            } else {
                // The plain form: a whole namespace enters scope.
                (target.to_string(), Binding::Glob)
            };
            self.imports.push(Import {
                target: Import::unplaced(target),
                path: target.to_string(),
                binds,
                origin: ImportOrigin::External { package },
                at,
            });
        }
    }

    // ── declarations ─────────────────────────────────────────────────────────

    fn children(&mut self, scope: &Scope, node: Node<'_>) {
        let mut cursor = node.walk();
        let kids: Vec<Node<'_>> = node.children(&mut cursor).collect();
        for child in kids {
            self.node(scope, child);
        }
    }

    fn node(&mut self, scope: &Scope, node: Node<'_>) {
        match node.kind() {
            "class_declaration" => self.type_declaration(scope, node, SymbolKind::Class),
            "interface_declaration" => self.type_declaration(scope, node, SymbolKind::Interface),
            "struct_declaration" | "record_declaration" | "record_struct_declaration" => {
                self.type_declaration(scope, node, SymbolKind::Struct)
            }
            "enum_declaration" => self.type_declaration(scope, node, SymbolKind::Enum),
            "method_declaration" | "constructor_declaration" => self.method(scope, node),
            "property_declaration" => self.property(scope, node),
            "field_declaration" => self.field_declaration(scope, node),
            "enum_member_declaration" => self.enum_member(scope, node),
            // A BLOCK threads its scope. A local declared in one statement is
            // in scope for every LATER sibling, and cloning the scope per
            // statement — which is what walking children uniformly does — made
            // `Widget w = new Widget(); w.Wide();` two unrelated statements with
            // an untypable receiver in the second.
            // A PREPROCESSOR BLOCK names the condition its declarations sit
            // under, and the arm split reads it. `#else` is named by what it is
            // the alternative TO, because the source writes no condition for it
            // and two unnamed branches would be one name.
            k if k.starts_with("preproc_") => {
                let mut inner = scope.clone();
                inner.condition = Some(match node.child_by_field_name("condition") {
                    Some(c) => {
                        format!("cfg:{}", self.text(c).split_whitespace().collect::<String>())
                    }
                    None => match scope.condition.as_deref() {
                        Some(outer) => format!("else({outer})"),
                        None => "cfg:else".to_string(),
                    },
                });
                self.children(&inner, node);
            }
            "block" => {
                let mut running = scope.clone();
                let mut cursor = node.walk();
                let kids: Vec<Node<'_>> = node.children(&mut cursor).collect();
                for child in kids {
                    if child.kind() == "local_declaration_statement" {
                        self.bind_locals(&mut running, child);
                    }
                    self.node(&running, child);
                }
            }
            "local_declaration_statement" => {
                let mut inner = scope.clone();
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() != "variable_declaration" {
                        continue;
                    }
                    // Only when the source WROTE a type. `var x = ...` leaves
                    // the name absent, which is what makes its receiver honestly
                    // unknown rather than guessed.
                    let declared = self.field_text(child, "type").filter(|t| *t != "var");
                    let mut vars = child.walk();
                    for v in child.children(&mut vars) {
                        if v.kind() == "variable_declarator"
                            && let Some(name) = v.child_by_field_name("name")
                            && let Some(ty) = declared
                        {
                            inner.locals.insert(self.text(name).to_string(), ty.to_string());
                        }
                    }
                    self.type_use(&inner, child, "type");
                }
                self.children(&inner, node);
            }
            _ => {
                self.expression(scope, node);
                self.children(scope, node);
            }
        }
    }

    /// Record the type the source WROTE for each name a declaration binds.
    ///
    /// Extracted so the block arm and the statement arm cannot disagree about
    /// what a declaration binds.
    fn bind_locals(&mut self, scope: &mut Scope, node: Node<'_>) {
        let mut cursor = node.walk();
        let decls: Vec<Node<'_>> =
            node.children(&mut cursor).filter(|c| c.kind() == "variable_declaration").collect();
        for decl in decls {
            // Only when the source WROTE a type. `var x = ...` leaves the name
            // absent, which is what makes its receiver honestly unknown rather
            // than guessed.
            let Some(ty) = self.field_text(decl, "type").filter(|t| *t != "var") else { continue };
            let mut vars = decl.walk();
            for v in decl.children(&mut vars) {
                if v.kind() == "variable_declarator"
                    && let Some(name) = v.child_by_field_name("name")
                {
                    scope.locals.insert(self.text(name).to_string(), ty.to_string());
                }
            }
        }
    }

    fn type_declaration(&mut self, scope: &Scope, node: Node<'_>, kind: SymbolKind) {
        let Some(name) = self.field_text(node, "name") else { return };
        let Ok(fqn) = self.declare(scope, name, Reach::Item) else { return };
        self.symbols.push(Symbol {
            fqn: fqn.clone(),
            kind,
            name: name.to_string(),
            span: span(node),
            visibility: self.visibility(node),
            docstring: None,
            declared_type: DeclaredType::Unstated,
            params: Vec::new(),
        });
        self.owned_by_the_enclosing_type(scope, &fqn, span(node));

        // **C# DOES NOT SAY WHICH BASE IS A CLASS.** `class Order : Entity,
        // IAudited` puts a base class and an interface in ONE list with one
        // syntax, and the grammar gives neither a field of its own. Java states
        // them in `superclass` and `interfaces`; C# states them in a `base_list`.
        //
        // So an INTERFACE's bases are all `Extends`, which the language makes
        // certain — an interface has no base class to confuse them with.
        //
        // A class's are all `Implements`, and that is a measured choice rather
        // than a reading of the syntax. C# allows at most ONE base class and it
        // must come first, so marking the first `Extends` would be right for a
        // class that has one and wrong for every class that implements only
        // interfaces — which is the common shape. `Implements` is wrong for at
        // most one entry per type, and never for a type with no base class.
        //
        // The ambiguity is RESOLVABLE and not resolved here: whether a target is
        // an interface is a fact about the target's own declaration, which the
        // scan holds and a single file does not (R7). That belongs to a later
        // pass, like every other cross-file question.
        let bases = match kind {
            SymbolKind::Interface => RelationKind::Extends,
            _ => RelationKind::Implements,
        };
        let mut cursor = node.walk();
        let list: Vec<Node<'_>> =
            node.children(&mut cursor).filter(|c| c.kind() == "base_list").collect();
        for clause in list {
            let mut inner = clause.walk();
            for base in clause.children(&mut inner) {
                if !matches!(
                    base.kind(),
                    "identifier" | "qualified_name" | "generic_name" | "predefined_type"
                ) {
                    continue;
                }
                let raw = self.text(base);
                self.relations.push(Relation {
                    kind: bases,
                    child: fqn.clone(),
                    parent: self.refer_to_type(raw, base),
                    at: span(base),
                });
            }
        }

        // A NESTED type extends the enclosing type's name rather than replacing
        // it. C# spells it `Outer.Inner`, which is what the language calls it
        // and what a `using` writes.
        let nested = match &scope.container {
            Container::Type { name: outer } => format!("{outer}.{name}"),
            Container::File => name.to_string(),
        };
        let mut inner = Scope {
            from: fqn,
            container: Container::Type { name: nested },
            locals: self.members_of(node),
            overloaded: overloaded_in(self.src, node),
            fn_depth: scope.fn_depth,
            container_at: scope.fn_depth,
            condition: scope.condition.clone(),
        };

        // A POSITIONAL RECORD DECLARES ITS MEMBERS IN ITS PARAMETER LIST, and
        // the list is a CHILD rather than a field — reading only the body sees
        // an empty type. `public record Row(Guid Id, string Name);` has no body
        // at all, and modern C# writes every DTO this way.
        //
        // MEASURED: `QuizDtos.cs` emitted 0 references against 265 counted.
        //
        // A CLASS's parameter list is a different thing with the same spelling.
        // C# 12 gives a class a primary constructor, and its parameters are
        // constructor parameters — in scope for the body, and type uses, but the
        // class declares no member for them. Only a record synthesises
        // properties, so only a record declares here.
        let declares_properties =
            matches!(kind, SymbolKind::Struct) && node.kind().starts_with("record");
        // A BODY MEMBER REPLACES THE SYNTHESISED ONE. C# lets a positional
        // record redeclare a positional property to give it an initialiser —
        // `record C(IList<T> Xs = null!) { public IList<T> Xs { get; init; } =
        // Xs ?? []; }` — and that is ONE property, not two. Declaring it from
        // both the parameter list and the body mints one identity twice, which
        // is what A7 reports.
        //
        // A record with NO BODY declares nothing here, and that is an OBSERVED
        // fact rather than a failed read. Collapsing the absent body to an empty
        // set with a defaulting combinator would spell the two the same way,
        // which is what R4 refuses — so the absence is written out.
        let mut body_declares: BTreeSet<String> = BTreeSet::new();
        if let Some(body) = node.child_by_field_name("body") {
            let mut cursor = body.walk();
            for c in body.children(&mut cursor) {
                if matches!(c.kind(), "property_declaration" | "field_declaration")
                    && let Some(name) = self.declared_name(c)
                {
                    body_declares.insert(name);
                }
            }
        }
        let mut cursor = node.walk();
        let lists: Vec<Node<'_>> =
            node.children(&mut cursor).filter(|c| c.kind() == "parameter_list").collect();
        for list in lists {
            let mut params = list.walk();
            let formals: Vec<Node<'_>> = list
                .children(&mut params)
                .filter(|p| p.is_named() && !matches!(p.kind(), "attribute_list" | "comment"))
                .collect();
            for p in formals {
                // The TYPE is a use site either way.
                self.type_use(&inner, p, "type");
                let Some(pname) = self.field_text(p, "name") else { continue };
                if let Some(ty) = self.field_text(p, "type") {
                    inner.locals.insert(pname.to_string(), ty.to_string());
                }
                if !declares_properties || body_declares.contains(pname) {
                    continue;
                }
                let Ok(member) = self.declare(&inner, pname, Reach::Field) else { continue };
                self.symbols.push(Symbol {
                    fqn: member.clone(),
                    kind: SymbolKind::Property,
                    name: pname.to_string(),
                    span: span(p),
                    visibility: Visibility::Public,
                    docstring: None,
                    declared_type: match self.field_text(p, "type") {
                        Some(t) => DeclaredType::Stated(t.to_string()),
                        None => DeclaredType::Unstated,
                    },
                    params: Vec::new(),
                });
                self.owned_by_the_enclosing_type(&inner, &member, span(p));
            }
        }

        if let Some(body) = node.child_by_field_name("body") {
            self.children(&inner, body);
        }
    }

    /// Every field and property this type declares, with the type WRITTEN for
    /// it. This is what makes a C# receiver typable where a JavaScript one is
    /// not.
    fn members_of(&self, node: Node<'_>) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let Some(body) = node.child_by_field_name("body") else { return out };
        let mut cursor = body.walk();
        for child in body.children(&mut cursor) {
            match child.kind() {
                "property_declaration" => {
                    if let (Some(name), Some(ty)) =
                        (self.field_text(child, "name"), self.field_text(child, "type"))
                    {
                        out.insert(name.to_string(), ty.to_string());
                    }
                }
                "field_declaration" => {
                    let mut inner = child.walk();
                    for decl in child.children(&mut inner) {
                        if decl.kind() != "variable_declaration" {
                            continue;
                        }
                        let Some(ty) = self.field_text(decl, "type") else { continue };
                        let mut vars = decl.walk();
                        for v in decl.children(&mut vars) {
                            if v.kind() == "variable_declarator"
                                && let Some(name) = v.child_by_field_name("name")
                            {
                                out.insert(self.text(name).to_string(), ty.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Split an OVERLOADED method into the callable a use site mints and the arm
    /// that implements this signature.
    ///
    /// The same shape `java::walk` and `rust::walk` use, for the same reason:
    /// two bodies of one name, told apart by what the SOURCE wrote. The
    /// signature does NOT go in the method's own identity — a call site `Msg(x)`
    /// cannot compose `Msg(String)` without type inference, so that would trade
    /// a lost declaration for an unresolvable call.
    fn split_into_variant(&mut self, scope: &Scope, node: Node<'_>, symbol: Symbol) -> Symbol {
        // EITHER reason splits. An overload is told apart by its signature; a
        // conditional body by the condition it sits under — and a single method
        // with ONE signature under `#if`/`#else` is two declarations that only
        // the condition separates.
        if !scope.overloaded.contains(&symbol.name) && scope.condition.is_none() {
            return symbol;
        }
        let Container::Type { name: ty } = &scope.container else { return symbol };
        let signature = match &scope.condition {
            Some(cond) => format!("{cond}{}", self.signature_of(node)),
            None => self.signature_of(node),
        };
        let Ok(arm) = fqn::define(&Form::MemberVariant {
            lang: Language::CSharp,
            package: self.package,
            module: "",
            ty,
            member: &symbol.name,
            condition: &signature,
            reach: Reach::Item,
        }) else {
            return symbol;
        };
        if !self.symbols.iter().any(|s| s.fqn == symbol.fqn) {
            self.symbols.push(Symbol { fqn: symbol.fqn.clone(), ..symbol.clone() });
        }
        self.relations.push(Relation {
            kind: RelationKind::Variant,
            child: arm.clone(),
            parent: Resolution::Resolved { fqn: symbol.fqn, via: Rung::DeclaredHere },
            at: symbol.span,
        });
        Symbol { fqn: arm, ..symbol }
    }

    /// The parameter list, as ONE fqn segment: `(string,int)`.
    ///
    /// The types the source WROTE, in order, whitespace removed because it is
    /// formatting. `()` for a no-argument overload, which is a real signature
    /// and not an absent one.
    fn signature_of(&self, node: Node<'_>) -> String {
        // THE TYPE PARAMETERS ARE PART OF THE SIGNATURE. `CreateQuery(Expression)`
        // and `CreateQuery<T>(Expression)` take the same parameter types and are
        // two different methods; a signature built from parameters alone spells
        // them identically and the arms collapse — which defeats the split.
        let generics: String = match node.child_by_field_name("type_parameters") {
            Some(t) => self.text(t).split_whitespace().collect(),
            None => String::new(),
        };
        let Some(list) = node.child_by_field_name("parameters") else {
            return format!("{generics}()");
        };
        let mut cursor = list.walk();
        let types: Vec<String> = list
            .children(&mut cursor)
            // ANY named parameter node, not the one kind. `params object[] args`
            // does not arrive as a plain `parameter`, so filtering to that kind
            // DROPPED it — and `Write(string)` and `Write(string, params
            // object[])` then spelled one signature between them. A node kind
            // list is a thing to keep in step with a grammar; "a named child
            // that is not an attribute or a comment" is not.
            .filter(|p| p.is_named() && !matches!(p.kind(), "attribute_list" | "comment"))
            .map(|p| match self.field_text(p, "type") {
                Some(t) => t.split_whitespace().collect::<String>(),
                // A parameter whose type the grammar gives no field for still
                // COUNTS — its presence is what distinguishes the overload, and
                // dropping it is what this arm exists to stop.
                None => self.text(p).split_whitespace().collect::<String>(),
            })
            .collect();
        format!("{generics}({})", types.join(","))
    }

    /// The name a member DECLARES, with its explicit interface when it has one.
    ///
    /// `object IEnumerator.Current` and `public T Current` are two different
    /// members of one type that share a leaf name, and C# itself spells the
    /// first `IEnumerator.Current`. Reading the `name` field alone puts them on
    /// one identity and one silently overwrites the other.
    fn declared_name(&self, node: Node<'_>) -> Option<String> {
        let name = self.field_text(node, "name")?;
        let mut cursor = node.walk();
        let explicit = node
            .children(&mut cursor)
            .find(|c| c.kind() == "explicit_interface_specifier")
            .map(|c| self.text(c).trim_end_matches('.').trim().to_string());
        Some(match explicit {
            // The interface's own last segment is enough: `IEnumerator.Current`
            // is what the language calls it, and a fully qualified prefix would
            // put a namespace inside a member name.
            Some(iface) => {
                let leaf = iface.rsplit('.').next().unwrap_or(&iface);
                format!("{leaf}.{name}")
            }
            None => name.to_string(),
        })
    }

    fn method(&mut self, scope: &Scope, node: Node<'_>) {
        let Some(name) = self.declared_name(node) else { return };
        let name = name.as_str();
        let Ok(fqn) = self.declare(scope, name, Reach::Item) else { return };
        let returns = match self.field_text(node, "returns") {
            Some(t) => DeclaredType::Stated(t.to_string()),
            // A constructor states no return type. Unstated is what the source
            // says, not a value standing in for a failed read.
            None => DeclaredType::Unstated,
        };

        let mut params = Vec::new();
        let mut inner = scope.clone();
        inner.from = fqn.clone();
        // The BODY is one level inside this method.
        inner.fn_depth = scope.fn_depth + 1;
        if let Some(list) = node.child_by_field_name("parameters") {
            let mut cursor = list.walk();
            let formals: Vec<Node<'_>> =
                list.children(&mut cursor).filter(|p| p.kind() == "parameter").collect();
            for p in formals {
                let Some(pname) = self.field_text(p, "name") else { continue };
                let declared_type = match self.field_text(p, "type") {
                    Some(t) => {
                        inner.locals.insert(pname.to_string(), t.to_string());
                        DeclaredType::Stated(t.to_string())
                    }
                    None => DeclaredType::Unstated,
                };
                params.push(Param {
                    name: pname.to_string(),
                    position: params.len() as u32,
                    declared_type,
                });
                self.type_use(scope, p, "type");
            }
        }

        let symbol = Symbol {
            fqn: fqn.clone(),
            kind: SymbolKind::Method,
            name: name.to_string(),
            span: span(node),
            visibility: self.visibility(node),
            docstring: None,
            declared_type: returns,
            params,
        };
        let symbol = self.split_into_variant(scope, node, symbol);
        let fqn = symbol.fqn.clone();
        inner.from = fqn.clone();
        self.symbols.push(symbol);
        self.owned_by_the_enclosing_type(scope, &fqn, span(node));
        self.type_use(scope, node, "returns");
        if let Some(body) = node.child_by_field_name("body") {
            // `node`, not `children` — the body IS the block, and the block arm
            // is what threads a local's type to the statements after it.
            // `children` would iterate the statements directly and skip it.
            self.node(&inner, body);
        }
    }

    /// `public int Count { get; set; }` — reached like a field, and CODE.
    ///
    /// [`SymbolKind::Property`] rather than `Field`, which is the distinction
    /// the fact vocabulary carries for exactly this shape and which A5 measures.
    /// Its accessors are walked, because `get => _count * 2;` holds use sites.
    fn property(&mut self, scope: &Scope, node: Node<'_>) {
        let Some(name) = self.declared_name(node) else { return };
        let name = name.as_str();
        let Ok(fqn) = self.declare(scope, name, Reach::Field) else { return };
        let declared = match self.field_text(node, "type") {
            Some(t) => DeclaredType::Stated(t.to_string()),
            None => DeclaredType::Unstated,
        };
        self.symbols.push(Symbol {
            fqn: fqn.clone(),
            kind: SymbolKind::Property,
            name: name.to_string(),
            span: span(node),
            visibility: self.visibility(node),
            docstring: None,
            declared_type: declared,
            params: Vec::new(),
        });
        self.owned_by_the_enclosing_type(scope, &fqn, span(node));
        self.type_use(scope, node, "type");

        let mut inner = scope.clone();
        inner.from = fqn;
        // An accessor is a BODY, so what it declares is local to it.
        inner.fn_depth = scope.fn_depth + 1;
        if let Some(accessors) = node.child_by_field_name("accessors") {
            self.children(&inner, accessors);
        }
        if let Some(value) = node.child_by_field_name("value") {
            self.children(&inner, value);
        }
    }

    fn field_declaration(&mut self, scope: &Scope, node: Node<'_>) {
        let mut cursor = node.walk();
        let decls: Vec<Node<'_>> =
            node.children(&mut cursor).filter(|c| c.kind() == "variable_declaration").collect();
        for decl in decls {
            let declared = match self.field_text(decl, "type") {
                Some(t) => DeclaredType::Stated(t.to_string()),
                None => DeclaredType::Unstated,
            };
            self.type_use(scope, decl, "type");
            let mut vars = decl.walk();
            let names: Vec<Node<'_>> =
                decl.children(&mut vars).filter(|v| v.kind() == "variable_declarator").collect();
            for v in names {
                let Some(name) = v.child_by_field_name("name").map(|n| self.text(n)) else {
                    continue;
                };
                let Ok(fqn) = self.declare(scope, name, Reach::Field) else { continue };
                self.symbols.push(Symbol {
                    fqn: fqn.clone(),
                    kind: SymbolKind::Field,
                    name: name.to_string(),
                    span: span(v),
                    visibility: self.visibility(node),
                    docstring: None,
                    declared_type: declared.clone(),
                    params: Vec::new(),
                });
                self.owned_by_the_enclosing_type(scope, &fqn, span(v));
                // An initialiser holds use sites like any other expression.
                self.children(scope, v);
            }
        }
    }

    fn enum_member(&mut self, scope: &Scope, node: Node<'_>) {
        let Some(name) = self.field_text(node, "name") else { return };
        let Ok(fqn) = self.declare(scope, name, Reach::Item) else { return };
        self.symbols.push(Symbol {
            fqn: fqn.clone(),
            kind: SymbolKind::EnumVariant,
            name: name.to_string(),
            span: span(node),
            visibility: Visibility::Public,
            docstring: None,
            declared_type: DeclaredType::Unstated,
            params: Vec::new(),
        });
        self.owned_by_the_enclosing_type(scope, &fqn, span(node));
    }

    /// What the modifiers say. C#'s default is `private` for a member and
    /// `internal` for a type, and neither is written — so an absent modifier is
    /// read as private rather than guessed as public.
    fn visibility(&self, node: Node<'_>) -> Visibility {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() != "modifier" {
                continue;
            }
            match self.text(child) {
                "public" => return Visibility::Public,
                "protected" | "internal" => return Visibility::Crate,
                "private" => return Visibility::Private,
                _ => {}
            }
        }
        Visibility::Private
    }

    // ── use sites ────────────────────────────────────────────────────────────

    fn type_use(&mut self, scope: &Scope, node: Node<'_>, field: &str) {
        let Some(ty) = node.child_by_field_name(field) else { return };
        for named in self.type_names_under(ty) {
            let raw = self.text(named);
            self.references.push(Reference {
                from: scope.from.clone(),
                kind: RefKind::TypeUse,
                at: span(named),
                target: self.refer_to_type(raw, named),
            });
        }
    }

    /// Every type NAME inside a type expression, including the arguments of a
    /// generic — `Dictionary<string, Order>` names three.
    fn type_names_under(&self, node: Node<'a>) -> Vec<Node<'a>> {
        let mut out = Vec::new();
        fn visit<'n>(node: Node<'n>, out: &mut Vec<Node<'n>>) {
            match node.kind() {
                "identifier" | "qualified_name" | "predefined_type" => out.push(node),
                "generic_name" => {
                    let mut cursor = node.walk();
                    for child in node.children(&mut cursor) {
                        match child.kind() {
                            "identifier" => out.push(child),
                            _ => visit(child, out),
                        }
                    }
                }
                _ => {
                    let mut cursor = node.walk();
                    for child in node.children(&mut cursor) {
                        visit(child, out);
                    }
                }
            }
        }
        visit(node, &mut out);
        out
    }

    /// Record what a call site was handed (spec 20 §7b), when it carries
    /// anything a derivation can read. Runs for EVERY invocation shape —
    /// including a bare generic call, which places no reference.
    fn record_call(&mut self, scope: &Scope, node: Node<'_>) {
        let Some(function) = node.child_by_field_name("function") else { return };
        let (name, receiver) = match function.kind() {
            "identifier" | "generic_name" => (function, Receiver::None),
            "member_access_expression" => {
                let Some(name) = function.child_by_field_name("name") else { return };
                let receiver = match function.child_by_field_name("expression") {
                    Some(e) if e.kind() == "invocation_expression" => Receiver::Call(span(e)),
                    Some(e) if e.kind() == "identifier" => Receiver::Name(self.text(e).to_string()),
                    Some(_) => Receiver::Other,
                    None => Receiver::None,
                };
                (name, receiver)
            }
            _ => return,
        };
        let (callee, type_args) = match name.kind() {
            "generic_name" => {
                let mut cursor = name.walk();
                let children: Vec<Node<'_>> = name.named_children(&mut cursor).collect();
                let Some(ident) = children.iter().find(|c| c.kind() == "identifier") else {
                    return;
                };
                let type_args = children
                    .iter()
                    .filter(|c| c.kind() == "type_argument_list")
                    .flat_map(|list| {
                        let mut cursor = list.walk();
                        list.named_children(&mut cursor)
                            .map(|t| self.text(t).to_string())
                            .collect::<Vec<_>>()
                    })
                    .collect();
                (self.text(*ident).to_string(), type_args)
            }
            _ => (self.text(name).to_string(), Vec::new()),
        };
        // No argument list is a call with no arguments, which is what the
        // source says — not a failed read.
        let args: Vec<CallArg> = match node.child_by_field_name("arguments") {
            Some(list) => {
                let mut cursor = list.walk();
                list.named_children(&mut cursor)
                    .filter(|a| a.kind() == "argument")
                    .map(|a| {
                        let mut cursor = a.walk();
                        // A named argument `name: value` puts the label first;
                        // the value is the last named child either way.
                        match a.named_children(&mut cursor).last() {
                            Some(value) => self.call_arg(value),
                            None => CallArg::Other,
                        }
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let readable = !type_args.is_empty() || args.iter().any(|a| !matches!(a, CallArg::Other));
        if !readable {
            return;
        }
        self.calls.push(CallSite {
            from: scope.from.clone(),
            at: span(node),
            callee,
            type_args,
            receiver,
            args,
        });
    }

    fn call_arg(&self, value: Node<'_>) -> CallArg {
        match value.kind() {
            "string_literal" => {
                let mut out = String::new();
                let mut cursor = value.walk();
                for part in value.named_children(&mut cursor) {
                    match part.kind() {
                        "string_literal_content" => out.push_str(self.text(part)),
                        "escape_sequence" => out.push_str(&unescape(self.text(part))),
                        _ => {}
                    }
                }
                CallArg::Str(out)
            }
            "verbatim_string_literal" => {
                let raw = self.text(value);
                match raw.strip_prefix("@\"").and_then(|r| r.strip_suffix('"')) {
                    Some(inner) => CallArg::Str(inner.replace("\"\"", "\"")),
                    None => CallArg::Other,
                }
            }
            "lambda_expression" => {
                let params: Vec<String> = match value.child_by_field_name("parameters") {
                    Some(p) if p.kind() == "implicit_parameter" || p.kind() == "identifier" => {
                        vec![self.text(p).to_string()]
                    }
                    Some(list) => {
                        let mut cursor = list.walk();
                        list.named_children(&mut cursor)
                            .filter_map(|p| self.field_text(p, "name").map(str::to_string))
                            .collect()
                    }
                    None => Vec::new(),
                };
                let member = value.child_by_field_name("body").and_then(|body| {
                    if body.kind() != "member_access_expression" {
                        return None;
                    }
                    let on = body.child_by_field_name("expression")?;
                    let on_param =
                        on.kind() == "identifier" && params.iter().any(|p| p == self.text(on));
                    on_param.then(|| self.field_text(body, "name").map(str::to_string)).flatten()
                });
                CallArg::Lambda { params, member, at: span(value) }
            }
            _ => CallArg::Other,
        }
    }

    fn expression(&mut self, scope: &Scope, node: Node<'_>) {
        match node.kind() {
            "invocation_expression" => {
                self.record_call(scope, node);
                let Some(function) = node.child_by_field_name("function") else { return };
                let target = match function.kind() {
                    // `Foo()` — a call on `this` or a static using.
                    "identifier" => self.unplaced(self.text(function), function, Reach::Item),
                    "member_access_expression" => {
                        let Some(name) = self.field_text(function, "name") else { return };
                        match function
                            .child_by_field_name("expression")
                            .and_then(|o| self.type_of(scope, o))
                        {
                            Some(ty) => self.refer_to_member(&ty, name, function, Reach::Item),
                            None => self.missed(
                                name,
                                function,
                                Reason::ReceiverTypeUnknown,
                                Reach::Item,
                            ),
                        }
                    }
                    _ => return,
                };
                self.references.push(Reference {
                    from: scope.from.clone(),
                    kind: RefKind::Calls,
                    at: span(node),
                    target,
                });
            }
            "object_creation_expression" => {
                let Some(ty) = node.child_by_field_name("type") else { return };
                let raw = self.text(ty);
                self.references.push(Reference {
                    from: scope.from.clone(),
                    kind: RefKind::Constructs,
                    at: span(node),
                    target: self.refer_to_type(raw, ty),
                });
            }
            // A member READ, which is the same shape as a call without the
            // parentheses. The call arm above handles the invoked case, and this
            // one must not fire for it — `children` walks the access inside an
            // invocation, so the guard is the parent's kind.
            "member_access_expression" => {
                if node.parent().is_some_and(|p| {
                    p.kind() == "invocation_expression"
                        && p.child_by_field_name("function").is_some_and(|f| f.id() == node.id())
                }) {
                    return;
                }
                let Some(name) = self.field_text(node, "name") else { return };
                let target = match node
                    .child_by_field_name("expression")
                    .and_then(|o| self.type_of(scope, o))
                {
                    Some(ty) => self.refer_to_member(&ty, name, node, Reach::Field),
                    None => self.missed(name, node, Reason::ReceiverTypeUnknown, Reach::Field),
                };
                self.references.push(Reference {
                    from: scope.from.clone(),
                    kind: RefKind::Reads,
                    at: span(node),
                    target,
                });
            }
            _ => {}
        }
    }

    /// The type of a receiver, when this scope STATES one. A lookup, never an
    /// inference — C# writes the type at nearly every binding.
    fn type_of(&self, scope: &Scope, node: Node<'_>) -> Option<String> {
        match node.kind() {
            "this_expression" | "this" => match &scope.container {
                Container::Type { name } => Some(name.clone()),
                Container::File => None,
            },
            "identifier" => {
                let name = self.text(node);
                scope.locals.get(name).cloned()
            }
            _ => None,
        }
    }

    // ── minting a reference ──────────────────────────────────────────────────

    /// A name the walk read as a type. `Unplaced`, because the ladder knows the
    /// usings and this does not (R7).
    fn refer_to_type(&self, raw: &str, at: Node<'_>) -> Resolution {
        match super::type_segment(raw) {
            Ok(segment) => self.unplaced(&segment, at, Reach::Item),
            Err(_) => self.missed(raw, at, Reason::UnhandledForm, Reach::Item),
        }
    }

    /// A member of a type this scope named. Placed only when the scan declares
    /// that type; otherwise the whole path goes to the ladder.
    ///
    /// THE REACH IS THE USE SITE'S, not a constant — a property read arrives at
    /// `Reach::Field` and a method call at `Reach::Item`, and a declaration's
    /// identity ends in the reach its own form minted. Minting one fixed reach
    /// here would mean a first-party property read could never meet its own
    /// declaration: the two strings would differ in exactly one segment. Java
    /// measured that as 22,316 field declarations against ZERO field edges.
    fn refer_to_member(&self, ty: &str, member: &str, at: Node<'_>, reach: Reach) -> Resolution {
        let Ok(ty) = super::type_segment(ty) else {
            return self.missed(member, at, Reason::UnhandledForm, Reach::Item);
        };
        if matches!(self.types.lookup(self.package, &ty), Home::Tabled { .. })
            && let Ok(fqn) = fqn::refer(&Form::Member {
                lang: Language::CSharp,
                package: self.package,
                module: "",
                ty: &ty,
                member,
                reach,
            })
        {
            return Resolution::Resolved { fqn, via: Rung::DeclaredHere };
        }
        // NOT OURS — hand the ladder the WHOLE PATH, not just the member.
        // `Math.Max(..)` dropped to a bare `Max` is a name no using binds; with
        // the path, the ladder finds `Math` in scope and names the member in the
        // framework. Safe here for the reason it is safe in Java: C# has no path
        // roots at all (`Grammar::roots` is empty), so an unbound path falls
        // through to the same miss rather than to a wrong first-party edge.
        Resolution::Unresolved {
            reason: Reason::Unplaced,
            evidence: Evidence {
                name: member.to_string(),
                node_kind: at.kind().to_string(),
                reach: Reach::Item,
                saw: vec![sensei_model::model::code_graph::facts::Observation::UnplacedType(
                    format!("{ty}.{member}"),
                )],
            },
        }
    }

    fn unplaced(&self, name: &str, at: Node<'_>, reach: Reach) -> Resolution {
        self.missed(name, at, Reason::Unplaced, reach)
    }

    fn missed(&self, name: &str, at: Node<'_>, reason: Reason, reach: Reach) -> Resolution {
        Resolution::Unresolved {
            reason,
            evidence: Evidence {
                name: name.to_string(),
                node_kind: at.kind().to_string(),
                reach,
                saw: Vec::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read a fixture the way the corpus does: once to learn where the types
    /// live, then again with those homes, because a member is placed only when
    /// the scan DECLARES its type.
    fn twice(text: &str) -> FileFacts {
        let source = Source { package: "unnamed", module: "", path: "src/F.cs", text };
        let first = read(&source, &TypeHomes::unknown()).expect("the fixture parses");
        let declared = first.package.clone();
        let homes = TypeHomes::of(first.symbols.iter().map(|s| (declared.as_str(), s)));
        read(&source, &homes).expect("the fixture parses")
    }

    fn named(facts: &FileFacts, name: &str) -> Vec<String> {
        facts.symbols.iter().filter(|s| s.name == name).map(|s| s.fqn.to_string()).collect()
    }

    fn calls_named<'f>(facts: &'f FileFacts, callee: &str) -> Vec<&'f CallSite> {
        facts.calls.iter().filter(|c| c.callee == callee).collect()
    }

    /// **A CALL SITE KEEPS ITS LITERALS, TYPE ARGUMENTS, LAMBDAS AND RECEIVER**
    /// (spec 20 §7b) — the three shapes EF Core configures a table in, none of
    /// which this walk knows to be EF's.
    ///
    /// Mutations that must break this: drop type arguments from `Entity<Order>`;
    /// record a chained receiver as `Other`; lose a lambda's member; record a
    /// call with nothing readable.
    #[test]
    fn a_call_site_keeps_what_a_derivation_can_read() {
        let facts = twice(
            r#"namespace Shop;
public class ShopContext : DbContext {
    protected override void OnModelCreating(ModelBuilder modelBuilder) {
        modelBuilder.HasDefaultSchema("sales");
        modelBuilder.Entity<Order>().ToTable("orders", "sales");
        modelBuilder.Entity<Customer>(b => { b.ToTable("customers"); b.HasKey(c => c.Code); });
        Log(modelBuilder);
    }
}
public class LineConfig : IEntityTypeConfiguration<Line> {
    public void Configure(EntityTypeBuilder<Line> builder) {
        builder.Property(l => l.Qty).HasColumnName("quantity");
    }
}
"#,
        );

        let entity = calls_named(&facts, "Entity");
        assert_eq!(entity.len(), 2, "{:#?}", facts.calls);
        assert_eq!(entity[0].type_args, ["Order"]);
        assert_eq!(entity[0].receiver, Receiver::Name("modelBuilder".into()));

        let to_table = calls_named(&facts, "ToTable");
        assert_eq!(to_table.len(), 2);
        assert_eq!(to_table[0].args, [CallArg::Str("orders".into()), CallArg::Str("sales".into())]);
        assert_eq!(
            to_table[0].receiver,
            Receiver::Call(entity[0].at),
            "a chained call hangs off the call before it"
        );
        assert_eq!(to_table[1].receiver, Receiver::Name("b".into()));

        let CallArg::Lambda { params, member, at } = &entity[1].args[0] else {
            panic!("Entity<Customer>(b => …) carries a lambda: {:?}", entity[1].args)
        };
        assert_eq!((params.as_slice(), member), (&["b".to_string()][..], &None));
        assert!(
            at.start_line <= to_table[1].at.start_line && to_table[1].at.end_line <= at.end_line,
            "the lambda's span contains the calls written inside it"
        );
        let has_key = calls_named(&facts, "HasKey");
        assert_eq!(
            has_key[0].args,
            [CallArg::Lambda {
                params: vec!["c".into()],
                member: Some("Code".into()),
                at: match &has_key[0].args[0] {
                    CallArg::Lambda { at, .. } => *at,
                    _ => unreachable!(),
                }
            }]
        );

        let renamed = calls_named(&facts, "HasColumnName");
        assert_eq!(renamed[0].args, [CallArg::Str("quantity".into())]);
        let property = calls_named(&facts, "Property");
        assert_eq!(renamed[0].receiver, Receiver::Call(property[0].at));
        assert!(property[0].from.as_str().contains("Configure"), "{}", property[0].from);

        assert_eq!(calls_named(&facts, "HasDefaultSchema")[0].args, [CallArg::Str("sales".into())]);
        assert!(calls_named(&facts, "Log").is_empty(), "a bare call carries nothing to read");

        // A literal is its VALUE: escapes resolved, a verbatim string's doubled
        // quote halved.
        let quoted =
            twice(r#"class C { void M() { b.ToTable("a\"b\tc"); b.ToTable(@"x""y\z"); } }"#);
        let tables = calls_named(&quoted, "ToTable");
        assert_eq!(tables[0].args, [CallArg::Str("a\"b\tc".into())]);
        assert_eq!(tables[1].args, [CallArg::Str("x\"y\\z".into())]);
    }

    /// A FILE-SCOPED namespace is the file's namespace, exactly as the block
    /// form is. C# 10 made it the default in new projects, so a walk that read
    /// only the block form would file every modern file under the caller's
    /// fallback package.
    ///
    /// MUTATION: drop `file_scoped_namespace_declaration` from
    /// `declared_namespace` — every declaration moves to the fallback package
    /// and nothing in the file resolves to it.
    #[test]
    fn a_file_scoped_namespace_is_the_files_namespace() {
        let facts = twice("namespace Contoso.Policy;\npublic class Order {}\n");
        assert_eq!(facts.package, "Contoso.Policy");
        assert!(
            named(&facts, "Order")[0].contains("Contoso.Policy"),
            "{:?}",
            named(&facts, "Order")
        );

        let block = twice("namespace Contoso.Policy { public class Order {} }\n");
        assert_eq!(block.package, "Contoso.Policy", "the block form reads the same");
    }

    /// A PROPERTY is its own kind, not a field.
    ///
    /// It is reached like a field and is CODE, which is the distinction
    /// `SymbolKind::Property` exists for and that A5 measures. Filing one as a
    /// field would make "how many properties does this type expose" unanswerable.
    ///
    /// MUTATION: emit `SymbolKind::Field` — the property and the backing field
    /// become indistinguishable and the count A5 reports is wrong by the number
    /// of properties in the corpus.
    #[test]
    fn a_property_is_a_property_and_a_field_is_a_field() {
        let facts = twice(
            "namespace P;\npublic class Order {\n  private int _count;\n  public int Count { get; set; }\n}\n",
        );
        let kind = |n: &str| {
            facts.symbols.iter().find(|s| s.name == n).map(|s| s.kind).unwrap_or(SymbolKind::Module)
        };
        assert_eq!(kind("Count"), SymbolKind::Property, "a property");
        assert_eq!(kind("_count"), SymbolKind::Field, "and a field is still a field");
    }

    /// **RULE ONE, built in.** A nested type is named under the type enclosing
    /// it, as `Outer.Inner` — which is also what C# calls it.
    ///
    /// Java and Python each needed this fixed after measurement found it. Here
    /// it is a test written before the corpus was ever read.
    ///
    /// MUTATION: push the leaf name — the two `Value` members collapse onto one
    /// identity.
    #[test]
    fn a_nested_type_is_named_under_the_type_that_encloses_it() {
        let facts = twice(
            "namespace P;\n\
             public class A { public class Options { public int Value; } }\n\
             public class B { public class Options { public int Value; } }\n",
        );
        let values = named(&facts, "Value");
        assert_eq!(values.len(), 2, "two declarations: {values:?}");
        let distinct: std::collections::BTreeSet<&String> = values.iter().collect();
        assert_eq!(distinct.len(), 2, "two declarations, two identities: {values:?}");
        assert!(
            values.iter().any(|f| f.contains("A.Options")),
            "a nested type carries its enclosing type: {values:?}"
        );
    }

    /// **RULE TWO, built in.** A local inside a method is not a member of the
    /// class — the class declares no such thing and no use site can reach one
    /// through it.
    ///
    /// MUTATION: drop the `fn_depth > container_at` guard in `declare` — the two
    /// locals are filed as members of `Repo` and collide on one identity.
    #[test]
    fn a_local_in_a_method_is_not_a_member_of_the_class() {
        let facts = twice(
            "namespace P;\n\
             public class Repo {\n\
             \x20 public int Find() { int row = 1; return row; }\n\
             \x20 public int Save() { int row = 2; return row; }\n\
             }\n",
        );
        let rows = named(&facts, "row");
        let distinct: std::collections::BTreeSet<&String> = rows.iter().collect();
        assert_eq!(distinct.len(), rows.len(), "no two locals share an identity: {rows:?}");
        assert!(
            rows.iter().all(|f| !f.contains("Repo·")),
            "a local is not a member of the class: {rows:?}"
        );
    }

    /// An OVERLOAD SET is one callable and one arm per signature — the shape
    /// rust's `cfg` arms and Java's overloads already take.
    ///
    /// MUTATION: return early from `split_into_variant` — the two `Msg` collapse
    /// onto one identity, which is what A7 reports.
    #[test]
    fn an_overload_set_is_one_callable_and_an_arm_per_signature() {
        let facts = twice(
            "namespace P;\n\
             public class C {\n\
             \x20 public void Msg(string a) {}\n\
             \x20 public void Msg(int a, int b) {}\n\
             \x20 public void Alone(string a) {}\n\
             }\n",
        );
        let msg = named(&facts, "Msg");
        let distinct: std::collections::BTreeSet<&String> = msg.iter().collect();
        assert_eq!(distinct.len(), 3, "the callable plus one arm each: {msg:?}");
        assert_eq!(
            facts.relations.iter().filter(|r| r.kind == RelationKind::Variant).count(),
            2,
            "one Variant relation per arm"
        );
        let alone = named(&facts, "Alone");
        assert_eq!(alone.len(), 1, "an unambiguous method stays one node: {alone:?}");
        assert!(!alone[0].contains('('), "and carries no signature: {alone:?}");
    }

    /// A GENERIC overload is a different overload, and the type parameters are
    /// what tell it from its non-generic sibling.
    ///
    /// `CreateQuery(Expression)` and `CreateQuery<TElement>(Expression)` take
    /// the same parameter TYPES, so a signature built from parameters alone
    /// spells them identically and the two arms collapse onto one identity —
    /// which defeats the split that exists to keep them apart.
    ///
    /// MEASURED on Contoso: this and the explicit-interface shape below are the
    /// whole of the same-file residue, at 112 collisions.
    ///
    /// MUTATION: drop the type parameters from `signature_of` — the two arms
    /// mint `(Expression)` twice.
    #[test]
    fn a_generic_overload_is_told_from_its_non_generic_sibling() {
        let facts = twice(
            "namespace P;\n\
             public class Provider {\n\
             \x20 public object CreateQuery(Expression e) { return e; }\n\
             \x20 public object CreateQuery<T>(Expression e) { return e; }\n\
             }\n",
        );
        let made = named(&facts, "CreateQuery");
        let distinct: std::collections::BTreeSet<&String> = made.iter().collect();
        assert_eq!(
            distinct.len(),
            3,
            "the callable plus one arm per signature, all distinct: {made:?}"
        );
        assert!(
            made.iter().any(|f| f.contains("<T>")),
            "the generic arm carries its type parameters: {made:?}"
        );
    }

    /// An EXPLICIT INTERFACE implementation is its own member.
    ///
    /// `public T Current` and `object IEnumerator.Current` are two different
    /// members that share a name, and C# itself spells the second
    /// `IEnumerator.Current`. Naming it `Current` alone puts them on one
    /// identity, and one silently overwrites the other.
    ///
    /// MUTATION: read only the `name` field — the two `Current` collapse.
    #[test]
    fn an_explicit_interface_member_carries_the_interface() {
        let facts = twice(
            "namespace P;\n\
             public class Cursor {\n\
             \x20 public int Current { get; set; }\n\
             \x20 object IEnumerator.Current { get { return 1; } }\n\
             }\n",
        );
        let found: Vec<String> = facts
            .symbols
            .iter()
            .filter(|s| s.name.ends_with("Current"))
            .map(|s| s.fqn.to_string())
            .collect();
        assert_eq!(found.len(), 2, "two declarations: {found:?}");
        let distinct: std::collections::BTreeSet<&String> = found.iter().collect();
        assert_eq!(distinct.len(), 2, "two declarations, two identities: {found:?}");
        assert!(
            found.iter().any(|f| f.contains("IEnumerator.Current")),
            "the explicit one carries its interface, as C# spells it: {found:?}"
        );
    }

    /// A `params` parameter is a parameter, and it is what tells
    /// `Write(string)` from `Write(string, params object[])`.
    ///
    /// MEASURED on Contoso: the T4-generated `IssueDetailsTemplate.cs` declares
    /// both, and dropping the second put them on one identity.
    ///
    /// MUTATION: filter the parameter list to a narrower node kind — the two
    /// arms mint `(string)` twice.
    #[test]
    fn a_params_parameter_is_part_of_the_signature() {
        let facts = twice(
            "namespace P;\n\
             public class W {\n\
             \x20 public void Write(string text) {}\n\
             \x20 public void Write(string format, params object[] args) {}\n\
             }\n",
        );
        let made = named(&facts, "Write");
        let distinct: std::collections::BTreeSet<&String> = made.iter().collect();
        assert_eq!(distinct.len(), 3, "the callable plus one arm each: {made:?}");
    }

    /// A POSITIONAL RECORD declares its members in its parameter list.
    ///
    /// `public record QuizListItemDto(Guid Id, string Name)` has NO body — the
    /// parameters are the type's public properties, and the record synthesises
    /// them. A walk that reads only the body sees an empty type.
    ///
    /// MEASURED on Contoso: `QuizDtos.cs` emitted 0 references against 265
    /// counted, and `ReportingDtos.cs` 1 against 764. Modern C# writes DTOs this
    /// way, so the gap is concentrated in exactly the files a reader most wants.
    ///
    /// A CLASS's parameter list is NOT the same thing. C# 12 gives a class a
    /// primary constructor whose parameters are constructor parameters, not
    /// properties — they are in scope for the body and they are type uses, but
    /// the class declares no member for them.
    ///
    /// MUTATION: read only the body — the record declares nothing and its
    /// parameter types stop being use sites.
    #[test]
    fn a_positional_record_declares_its_parameters() {
        let facts = twice(
            "namespace P;\n\
             public record Row(Guid Id, string Name);\n\
             public class Svc(ILogger log) { public void Go() {} }\n",
        );
        let kind = |n: &str| facts.symbols.iter().find(|s| s.name == n).map(|s| s.kind);
        assert_eq!(kind("Id"), Some(SymbolKind::Property), "a record parameter IS a property");
        assert_eq!(kind("Name"), Some(SymbolKind::Property));
        assert_eq!(kind("log"), None, "a class's primary-constructor parameter declares no member");

        // A BODY MEMBER REPLACES THE SYNTHESISED ONE — C# lets a positional
        // record redeclare a positional property to give it an initialiser, and
        // that is ONE property. Declaring from both sides mints one identity
        // twice, which A7 reports as a collision.
        //
        // MUTATION: drop the `body_declares` check — `Kept` is declared twice.
        let both = twice(
            "namespace P;\n\
             public record Cfg(IList<int> Kept = null!) {\n\
             \x20 public IList<int> Kept { get; init; } = Kept ?? [];\n\
             }\n",
        );
        assert_eq!(
            both.symbols.iter().filter(|s| s.name == "Kept").count(),
            1,
            "the body's member replaces the synthesised one"
        );

        // And the parameter TYPES are use sites either way.
        let uses: Vec<String> = facts
            .references
            .iter()
            .filter(|r| r.kind == RefKind::TypeUse)
            .map(|r| match &r.target {
                Resolution::Unresolved { evidence, .. } => evidence.name.clone(),
                Resolution::Resolved { fqn, .. } => fqn.to_string(),
            })
            .collect();
        for wanted in ["Guid", "string", "ILogger"] {
            assert!(uses.iter().any(|u| u.contains(wanted)), "{wanted} is a use site: {uses:?}");
        }
    }

    /// CONDITIONAL COMPILATION is one callable and one arm per condition —
    /// rust's `cfg` problem in C#'s syntax.
    ///
    /// `#if SILVERLIGHT` / `#else` around two `GetHyperLink` bodies is two
    /// BODIES of one method: both are in the codebase, which is what this
    /// indexer describes, and exactly one is in any given build. Merged onto one
    /// node the call graph claims every build makes every call, which R4 ranks
    /// below making none.
    ///
    /// MEASURED on Contoso: 74 of 414 collisions, the whole of A7's residue.
    ///
    /// MUTATION: return early from the preproc arm — the two bodies collapse
    /// onto one identity and their outbound edges merge.
    #[test]
    fn a_conditional_declaration_is_one_callable_and_an_arm_per_condition() {
        let facts = twice(
            "namespace P;\n\
             public class W {\n\
             #if SILVERLIGHT\n\
             \x20 private void Draw(int a) {}\n\
             #else\n\
             \x20 private void Draw(long a) {}\n\
             #endif\n\
             }\n",
        );
        let made = named(&facts, "Draw");
        let distinct: std::collections::BTreeSet<&String> = made.iter().collect();
        assert_eq!(
            distinct.len(),
            3,
            "the callable plus one arm per condition, all distinct: {made:?}"
        );
        assert!(
            made.iter().all(|f| f.contains("W")),
            "and every one is a member of its class, not a free item: {made:?}"
        );
    }

    /// A PARTIAL type is ONE type, and two files declaring it mint one identity
    /// — which is the language's own answer, not a collision.
    ///
    /// Stated as a test because the A7 measurement must not read it as a defect:
    /// it is the one shape where two declarations SHOULD share a name.
    #[test]
    fn two_parts_of_a_partial_type_mint_one_identity() {
        let a = twice("namespace P;\npublic partial class Order { public int Id; }\n");
        let b = twice("namespace P;\npublic partial class Order { public int Total; }\n");
        assert_eq!(named(&a, "Order"), named(&b, "Order"), "both parts are the same type");
    }

    /// The three `using` shapes bind different things, and collapsing them would
    /// make the plain form claim to import a type called `Text`.
    ///
    /// MUTATION: emit `Binding::Name` for the plain form — every `using` then
    /// binds the namespace's last segment as if it were a type, and no
    /// declaration anywhere mints that name.
    #[test]
    fn a_using_binds_what_its_shape_says_it_binds() {
        let facts = twice(
            "using System.Text;\nusing static System.Math;\nusing Sb = System.Text.StringBuilder;\nnamespace P;\npublic class C {}\n",
        );
        let by_path = |p: &str| facts.imports.iter().find(|i| i.path == p).map(|i| i.binds.clone());
        assert!(
            matches!(by_path("System.Text"), Some(Binding::Glob)),
            "a plain using brings a whole NAMESPACE into scope: {:?}",
            by_path("System.Text")
        );
        assert!(
            matches!(by_path("System.Math"), Some(Binding::MemberOf { .. })),
            "`using static` brings a TYPE's members: {:?}",
            by_path("System.Math")
        );
        assert!(
            matches!(by_path("System.Text.StringBuilder"), Some(Binding::Name(ref n)) if n == "Sb"),
            "an alias binds ONE name: {:?}",
            by_path("System.Text.StringBuilder")
        );
    }

    /// An interface's bases are `Extends`; a class's are `Implements`.
    ///
    /// C# gives both ONE syntax, so this is a decision the module header
    /// records rather than a reading of the grammar: at most one base of a class
    /// is a class, it must come first, and nothing in the syntax says whether
    /// there is one. `Implements` is wrong for at most one entry per type and
    /// never for a type with no base class, which is the common shape.
    #[test]
    fn a_base_list_is_read_by_what_declares_it() {
        let facts = twice(
            "namespace P;\npublic interface IAudited {}\npublic interface ITimed : IAudited {}\npublic class Order : IAudited {}\n",
        );
        let kinds: Vec<RelationKind> = facts
            .relations
            .iter()
            .filter(|r| matches!(r.kind, RelationKind::Extends | RelationKind::Implements))
            .map(|r| r.kind)
            .collect();
        assert!(kinds.contains(&RelationKind::Extends), "the interface extends: {kinds:?}");
        assert!(kinds.contains(&RelationKind::Implements), "the class implements: {kinds:?}");
    }

    /// A receiver whose type the source WROTE is typable, which is what makes a
    /// C# call graph better than a JavaScript one.
    #[test]
    fn a_written_type_makes_its_receiver_resolvable() {
        let facts = twice(
            "namespace P;\n\
             public class Widget { public int Wide() { return 1; } }\n\
             public class Use { public int Go() { Widget w = new Widget(); return w.Wide(); } }\n",
        );
        let calls: Vec<String> = facts
            .references
            .iter()
            .filter(|r| r.kind == RefKind::Calls)
            .filter_map(|r| match &r.target {
                Resolution::Resolved { fqn, .. } => Some(fqn.to_string()),
                Resolution::Unresolved { .. } => None,
            })
            .collect();
        assert!(
            calls.iter().any(|c| c.contains("Widget") && c.contains("Wide")),
            "the written type places the call: {calls:?}"
        );
    }
}
