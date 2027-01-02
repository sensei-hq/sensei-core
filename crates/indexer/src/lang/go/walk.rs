//! The Go walk — one pass, every declaration and every use site (R1, R2).
//!
//! Go's shape forces three differences from its siblings here:
//!
//! - **Methods sit BESIDE their types.** `func (r *Repo) Find(…)` is a
//!   top-level declaration whose receiver names the container, so a method
//!   is minted under the receiver's base type wherever in the file (or
//!   package) it is written — the container is a path the receiver states,
//!   never a body the walk is inside.
//! - **Bodies declare nothing.** A `var` inside a function is a local; the
//!   package's symbols are only what stands at file scope. The walk never
//!   descends into a body looking for declarations.
//! - **A field may have no name.** An embedded struct field
//!   (`type S struct { *Cache }`) is a promoted slot named by its type;
//!   an embedded interface is a stated `Extends` relation. Both arrive as
//!   a `field_declaration`/`type_elem` with a type and no name, and the
//!   absence of the name is the whole signal.

use std::collections::BTreeMap;

use tree_sitter::Node;

use super::super::{Home, ReadError, Source, TypeHomes};
use sensei_model::model::code_graph::facts::{
    Binding, DeclaredType, Evidence, FileFacts, Fqn, Import, ImportOrigin, Language, Observation,
    Param, Reason, RefKind, Reference, Relation, RelationKind, Resolution, Rung, Span, Symbol,
    SymbolKind, Visibility,
};
use sensei_model::model::code_graph::fqn::{self, Form, FqnError, Reach};

/// Read one Go file.
pub fn read(source: &Source<'_>, types: &TypeHomes) -> Result<FileFacts, ReadError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .map_err(|e| ReadError::GrammarUnavailable(e.to_string()))?;
    let tree = parser.parse(source.text, None).ok_or(ReadError::NotParsed)?;
    let root = tree.root_node();

    let declared = declared_package(source.text, root).unwrap_or_else(|| source.module.to_string());
    let stem =
        source.path.rsplit('/').next().unwrap_or(source.path).trim_end_matches(".go").to_string();
    let file = fqn::define(&Form::Item {
        lang: Language::Go,
        package: source.package,
        module: source.module,
        name: &stem,
        reach: Reach::Mod,
    })
    .map_err(ReadError::NoFileIdentity)?;

    let mut walk = Walk {
        src: source.text,
        package: source.package,
        module: source.module,
        types,
        symbols: Vec::new(),
        references: Vec::new(),
        relations: Vec::new(),
        imports: Vec::new(),
    };
    let from = file.clone();
    walk.imports_of(root);
    walk.top_level(&from, root);
    walk.symbols.insert(0, super::super::common::file_module(file, &stem, source.text));

    Ok(FileFacts {
        language: Language::Go,
        // The DECLARED name, as Kotlin records its package: the facts a
        // reader sees say `package store`. Identity lives in
        // package+module on every symbol (see `mod` docs), not here.
        package: declared,
        module: source.module.to_string(),
        path: source.path.to_string(),
        symbols: walk.symbols,
        references: walk.references,
        relations: walk.relations,
        imports: walk.imports,
        schema: Vec::new(),
        calls: Vec::new(),
    })
}

/// The `package` clause's name, if the file has one.
fn declared_package(src: &str, root: Node<'_>) -> Option<String> {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() == "package_clause" {
            let mut inner = child.walk();
            for part in child.children(&mut inner) {
                if part.kind() == "package_identifier" {
                    return Some(src[part.byte_range()].to_string());
                }
            }
        }
    }
    None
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

/// Exportedness IS visibility in Go: an uppercase first letter exports
/// the name beyond its package.
fn visibility_of(name: &str) -> Visibility {
    match name.chars().next() {
        Some(c) if c.is_uppercase() => Visibility::Public,
        _ => Visibility::Private,
    }
}

struct Walk<'a> {
    src: &'a str,
    package: &'a str,
    module: &'a str,
    types: &'a TypeHomes,
    symbols: Vec<Symbol>,
    references: Vec<Reference>,
    relations: Vec<Relation>,
    imports: Vec<Import>,
}

impl<'a> Walk<'a> {
    fn text(&self, node: Node<'_>) -> &'a str {
        &self.src[node.byte_range()]
    }

    fn declare_item(&self, name: &str, reach: Reach) -> Result<Fqn, FqnError> {
        fqn::define(&Form::Item {
            lang: Language::Go,
            package: self.package,
            module: self.module,
            name,
            reach,
        })
    }

    fn declare_member(&self, ty: &str, member: &str, reach: Reach) -> Result<Fqn, FqnError> {
        fqn::define(&Form::Member {
            lang: Language::Go,
            package: self.package,
            module: self.module,
            ty,
            member,
            reach,
        })
    }

    fn push_symbol(
        &mut self,
        fqn: Fqn,
        kind: SymbolKind,
        name: &str,
        at: Node<'_>,
        declared_type: DeclaredType,
        params: Vec<Param>,
    ) {
        self.symbols.push(Symbol {
            fqn,
            kind,
            name: name.to_string(),
            span: span(at),
            visibility: visibility_of(name),
            docstring: None,
            declared_type,
            params,
        });
    }

    // ── imports ──────────────────────────────────────────────────────────────

    fn imports_of(&mut self, root: Node<'a>) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "import_spec" => self.import_spec(child),
                    k if k.contains("import") => stack.push(child),
                    _ => {}
                }
            }
        }
    }

    fn import_spec(&mut self, spec: Node<'a>) {
        let path_node = spec.child_by_field_name("path");
        let Some(path_node) = path_node else { return };
        // The string literal's content, unquoted by hand (Go import paths
        // carry no escapes worth modelling — a backquoted path is verbatim).
        let raw = self.text(path_node);
        let path = raw
            .trim_start_matches('"')
            .trim_end_matches('"')
            .trim_start_matches('`')
            .trim_end_matches('`')
            .to_string();
        let binds = match spec.child_by_field_name("name") {
            Some(name) if self.text(name) == "." => Binding::Glob,
            Some(name) if self.text(name) == "_" => return, // binds nothing
            Some(name) => Binding::Name(self.text(name).to_string()),
            None => Binding::Name(
                path.rsplit('/').next().unwrap_or(&path).replace('-', "_").to_string(),
            ),
        };
        self.imports.push(Import {
            target: Import::unplaced(&path),
            path,
            binds,
            origin: ImportOrigin::External { package: String::new() },
            at: span(spec),
        });
    }

    // ── declarations ─────────────────────────────────────────────────────────

    fn top_level(&mut self, from: &Fqn, root: Node<'a>) {
        let mut cursor = root.walk();
        let kids: Vec<Node<'a>> = root.children(&mut cursor).collect();
        for child in kids {
            match child.kind() {
                "type_declaration" => {
                    let mut c = child.walk();
                    for spec in child.children(&mut c).filter(|n| n.kind() == "type_spec") {
                        self.type_spec(from, spec);
                    }
                }
                "function_declaration" => self.function(from, child, None),
                "method_declaration" => {
                    let receiver =
                        child.child_by_field_name("receiver").and_then(|r| self.receiver_type(r));
                    self.function(from, child, receiver);
                }
                "var_declaration" => self.value_spec(from, child, SymbolKind::Static),
                "const_declaration" => self.value_spec(from, child, SymbolKind::Const),
                _ => {}
            }
        }
    }

    /// The base type a receiver names: `(r *Repo[T])` → `Repo`.
    fn receiver_type(&self, receiver: Node<'a>) -> Option<String> {
        // receiver parameter_list > parameter_declaration (type: …)
        let mut cursor = receiver.walk();
        for param in receiver.children(&mut cursor) {
            if param.kind() == "parameter_declaration"
                && let Some(ty) = param.child_by_field_name("type")
            {
                return super::type_segment(self.text(ty)).ok();
            }
        }
        None
    }

    fn type_spec(&mut self, from: &Fqn, spec: Node<'a>) {
        let Some(name_node) = spec.child_by_field_name("name") else { return };
        let name = self.text(name_node).to_string();
        let Some(ty_node) = spec.child_by_field_name("type") else { return };
        // `type A = B` carries a bare `=` child the tree does not name.
        let is_alias = {
            let mut c = spec.walk();
            spec.children(&mut c).any(|n| n.kind() == "=")
        };
        let kind = match ty_node.kind() {
            "struct_type" => SymbolKind::Struct,
            "interface_type" => SymbolKind::Interface,
            _ => SymbolKind::TypeAlias,
        };
        let kind = if is_alias { SymbolKind::TypeAlias } else { kind };
        let Ok(fqn) = self.declare_item(&name, Reach::Item) else { return };
        self.push_symbol(fqn.clone(), kind, &name, spec, DeclaredType::Unstated, Vec::new());
        self.relations.push(Relation {
            kind: RelationKind::Contains,
            child: fqn.clone(),
            parent: Resolution::Resolved { fqn: from.clone(), via: Rung::DeclaredHere },
            at: span(spec),
        });

        match ty_node.kind() {
            "struct_type" => self.struct_fields(&fqn, &name, ty_node),
            "interface_type" => self.interface_members(&fqn, &name, ty_node),
            _ => {
                self.type_refs(from, ty_node);
            }
        }
    }

    fn struct_fields(&mut self, ty_fqn: &Fqn, ty_name: &str, ty_node: Node<'a>) {
        let Some(list) =
            ty_node.children(&mut ty_node.walk()).find(|n| n.kind() == "field_declaration_list")
        else {
            return;
        };
        let mut cursor = list.walk();
        for field in list.children(&mut cursor).filter(|n| n.kind() == "field_declaration") {
            let Some(ty) = field.child_by_field_name("type") else { continue };
            self.type_refs(ty_fqn, ty);
            let name = match field.child_by_field_name("name") {
                Some(n) => self.text(n).to_string(),
                // Embedded: the slot is named by its type. A type that
                // names nothing (a func type) declares no slot to take.
                None => {
                    let Ok(segment) = super::type_segment(self.text(ty)) else {
                        continue;
                    };
                    segment
                }
            };
            let Ok(member) = self.declare_member(ty_name, &name, Reach::Field) else { continue };
            self.push_symbol(
                member.clone(),
                SymbolKind::Field,
                &name,
                field,
                DeclaredType::Stated(self.text(ty).to_string()),
                Vec::new(),
            );
            self.relations.push(Relation {
                kind: RelationKind::Owns,
                child: member,
                parent: Resolution::Resolved { fqn: ty_fqn.clone(), via: Rung::DeclaredHere },
                at: span(field),
            });
        }
    }

    fn interface_members(&mut self, ty_fqn: &Fqn, ty_name: &str, ty_node: Node<'a>) {
        let mut cursor = ty_node.walk();
        for elem in ty_node.children(&mut cursor) {
            match elem.kind() {
                "method_elem" => {
                    let Some(name_node) = elem.child_by_field_name("name") else { continue };
                    let name = self.text(name_node).to_string();
                    let params = self.params_of(elem, ty_fqn);
                    let Ok(member) = self.declare_member(ty_name, &name, Reach::Item) else {
                        continue;
                    };
                    let returns = match elem.child_by_field_name("result") {
                        Some(r) => DeclaredType::Stated(self.text(r).to_string()),
                        None => DeclaredType::Unstated,
                    };
                    self.push_symbol(
                        member.clone(),
                        SymbolKind::Method,
                        &name,
                        elem,
                        returns,
                        params,
                    );
                    self.relations.push(Relation {
                        kind: RelationKind::Owns,
                        child: member,
                        parent: Resolution::Resolved {
                            fqn: ty_fqn.clone(),
                            via: Rung::DeclaredHere,
                        },
                        at: span(elem),
                    });
                }
                // An embedded interface (plain or with a type set) is a
                // stated relation.
                "type_elem" => {
                    let mut inner = elem.walk();
                    for part in elem.children(&mut inner) {
                        if matches!(
                            part.kind(),
                            "type_identifier" | "qualified_type" | "union_type" | "interface_type"
                        ) {
                            self.relations.push(Relation {
                                kind: RelationKind::Extends,
                                child: ty_fqn.clone(),
                                parent: self.refer_to_type(self.text(part), part),
                                at: span(part),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Parameters of a `parameter_list` under `node`, emitting type uses.
    /// Returns the records and records each stated local's type for the
    /// body's receiver-typed calls.
    fn params_of(&mut self, node: Node<'a>, from: &Fqn) -> Vec<Param> {
        let mut out = Vec::new();
        let Some(list) = node.children(&mut node.walk()).find(|n| n.kind() == "parameter_list")
        else {
            return out;
        };
        self.params_in_list(list, from, &mut out, &mut BTreeMap::new());
        out
    }

    fn params_in_list(
        &mut self,
        list: Node<'a>,
        from: &Fqn,
        out: &mut Vec<Param>,
        locals: &mut BTreeMap<String, String>,
    ) {
        let mut cursor = list.walk();
        for param in list.children(&mut cursor).filter(|n| n.kind() == "parameter_declaration") {
            let ty_node = param.child_by_field_name("type");
            if let Some(ty) = ty_node {
                self.type_refs(from, ty);
            }
            let declared_type = match ty_node {
                Some(ty) => DeclaredType::Stated(self.text(ty).to_string()),
                None => DeclaredType::Unstated,
            };
            // One declaration may name several parameters (`a, b int`).
            let mut names: Vec<String> = Vec::new();
            let mut pc = param.walk();
            for part in param.children(&mut pc) {
                if part.kind() == "identifier" {
                    names.push(self.text(part).to_string());
                }
            }
            if names.is_empty() {
                names.push(String::new());
            }
            for name in names {
                if let DeclaredType::Stated(t) = &declared_type
                    && !name.is_empty()
                {
                    locals.insert(name.clone(), t.clone());
                }
                out.push(Param {
                    name,
                    position: out.len() as u32,
                    declared_type: declared_type.clone(),
                });
            }
        }
    }

    fn function(&mut self, from: &Fqn, node: Node<'a>, receiver: Option<String>) {
        let Some(name_node) = node.child_by_field_name("name") else { return };
        let name = self.text(name_node).to_string();
        let (fqn, kind) = match &receiver {
            Some(ty) => {
                let Ok(f) = self.declare_member(ty, &name, Reach::Item) else { return };
                (f, SymbolKind::Method)
            }
            None => {
                let Ok(f) = self.declare_item(&name, Reach::Item) else { return };
                (f, SymbolKind::Function)
            }
        };
        let mut locals: BTreeMap<String, String> = BTreeMap::new();
        if let Some(ty) = &receiver {
            // The receiver itself is a typed local inside the body.
            if let Some(recv) = node.child_by_field_name("receiver") {
                let mut cursor = recv.walk();
                for param in recv.children(&mut cursor) {
                    if param.kind() == "parameter_declaration" {
                        let mut pc = param.walk();
                        for part in param.children(&mut pc) {
                            if part.kind() == "identifier" {
                                locals.insert(self.text(part).to_string(), ty.clone());
                            }
                        }
                        if let Some(ty_node) = param.child_by_field_name("type") {
                            self.type_refs(from, ty_node);
                        }
                    }
                }
            }
        }
        let mut params = Vec::new();
        if let Some(list) = node.child_by_field_name("parameters") {
            self.params_in_list(list, from, &mut params, &mut locals);
        }
        if let Some(result) = node.child_by_field_name("result") {
            self.type_refs(from, result);
        }
        // The RESULT is stated verbatim — a signature a reader can check
        // (B6 return types), never inferred.
        let returns = match node.child_by_field_name("result") {
            Some(r) => DeclaredType::Stated(self.text(r).to_string()),
            None => DeclaredType::Unstated,
        };
        self.push_symbol(fqn.clone(), kind, &name, node, returns, params);
        self.relations.push(Relation {
            kind: match kind {
                SymbolKind::Method => RelationKind::Owns,
                _ => RelationKind::Contains,
            },
            child: fqn,
            parent: Resolution::Resolved { fqn: from.clone(), via: Rung::DeclaredHere },
            at: span(node),
        });
        if let Some(body) = node.child_by_field_name("body") {
            self.calls_in(from, body, &locals, None);
        }
    }

    fn value_spec(&mut self, from: &Fqn, decl: Node<'a>, kind: SymbolKind) {
        let spec_kind = match kind {
            SymbolKind::Const => "const_spec",
            _ => "var_spec",
        };
        let mut cursor = decl.walk();
        for spec in decl.children(&mut cursor).filter(|n| n.kind() == spec_kind) {
            if let Some(ty) = spec.child_by_field_name("type") {
                self.type_refs(from, ty);
            }
            let mut pc = spec.walk();
            for part in spec.children(&mut pc) {
                if part.kind() != "identifier" {
                    continue;
                }
                let name = self.text(part).to_string();
                let Ok(fqn) = self.declare_item(&name, Reach::Item) else { continue };
                let declared_type = spec
                    .child_by_field_name("type")
                    .map(|t| DeclaredType::Stated(self.text(t).to_string()))
                    .unwrap_or(DeclaredType::Unstated);
                self.push_symbol(fqn.clone(), kind, &name, part, declared_type, Vec::new());
                self.relations.push(Relation {
                    kind: RelationKind::Contains,
                    child: fqn,
                    parent: Resolution::Resolved { fqn: from.clone(), via: Rung::DeclaredHere },
                    at: span(part),
                });
            }
            if let Some(value) = spec.child_by_field_name("value") {
                self.calls_in(from, value, &BTreeMap::new(), None);
            }
        }
    }

    // ── references ───────────────────────────────────────────────────────────

    /// Every type name a type subtree states, as a TypeUse reference.
    fn type_refs(&mut self, from: &Fqn, node: Node<'a>) {
        let mut stack = vec![node];
        while let Some(n) = stack.pop() {
            match n.kind() {
                "type_identifier" | "qualified_type" => {
                    self.references.push(Reference {
                        from: from.clone(),
                        kind: RefKind::TypeUse,
                        at: span(n),
                        target: self.refer_to_type(self.text(n), n),
                    });
                    continue; // the name is the whole fact; do not descend
                }
                "interface_type" => {
                    // Embedded elements state types too; methods are reads of
                    // their signatures, handled by params_of at declaration.
                    let mut c = n.walk();
                    for child in n.children(&mut c) {
                        if child.kind() == "type_elem" {
                            stack.push(child);
                        }
                    }
                    continue;
                }
                "struct_type" => {
                    let mut c = n.walk();
                    for child in n.children(&mut c) {
                        if child.kind() == "field_declaration_list" {
                            stack.push(child);
                        }
                    }
                    continue;
                }
                _ => {}
            }
            let mut cursor = n.walk();
            for child in n.children(&mut cursor) {
                stack.push(child);
            }
        }
    }

    /// Call sites in a body: bare `f(…)`, selector `r.M(…)` on a stated
    /// receiver type, and qualified `pkg.F(…)` handed to the ladder whole.
    fn calls_in(
        &mut self,
        from: &Fqn,
        node: Node<'a>,
        locals: &BTreeMap<String, String>,
        _ignored: Option<()>,
    ) {
        let mut stack = vec![node];
        while let Some(n) = stack.pop() {
            if n.kind() == "call_expression" {
                self.call_site(from, n, locals);
            }
            if n.kind() == "composite_literal"
                && let Some(ty) = n.child_by_field_name("type")
            {
                // `&Repo{…}` BUILDS a value of the type — construction is
                // its own edge kind (factory detection reads exactly that).
                self.references.push(Reference {
                    from: from.clone(),
                    kind: RefKind::Constructs,
                    at: span(n),
                    target: self.refer_to_type(self.text(ty), ty),
                });
            }
            // A nested func literal is still this file's body text; its
            // parameters are NOT in `locals`, so calls on them miss honestly
            // (ReceiverTypeUnknown) rather than guessing.
            let mut cursor = n.walk();
            for child in n.children(&mut cursor) {
                stack.push(child);
            }
        }
    }

    fn call_site(&mut self, from: &Fqn, call: Node<'a>, locals: &BTreeMap<String, String>) {
        let Some(callee) = call.child_by_field_name("function") else { return };
        let target = match callee.kind() {
            "identifier" => self.unplaced(self.text(callee), callee, Reach::Item),
            "selector_expression" => {
                let operand = callee.child_by_field_name("operand");
                let field = callee.child_by_field_name("field");
                let (Some(operand), Some(field)) = (operand, field) else { return };
                let member = self.text(field).to_string();
                match (operand.kind(), locals.get(self.text(operand))) {
                    ("identifier", Some(ty)) => self.refer_to_member(ty, &member, callee),
                    ("identifier", None) => Resolution::Unresolved {
                        reason: Reason::Unplaced,
                        evidence: Evidence {
                            name: member,
                            node_kind: callee.kind().to_string(),
                            reach: Reach::Item,
                            saw: vec![Observation::UnplacedType(self.text(callee).to_string())],
                        },
                    },
                    _ => self.missed(&member, callee, Reason::ReceiverTypeUnknown, Reach::Item),
                }
            }
            _ => return,
        };
        self.references.push(Reference {
            from: from.clone(),
            kind: RefKind::Calls,
            at: span(call),
            target,
        });
    }

    // ── minting a reference ──────────────────────────────────────────────────

    fn refer_to_type(&self, raw: &str, at: Node<'_>) -> Resolution {
        match super::type_segment(raw) {
            Ok(segment) => {
                // A type this scan declares in this package resolves HERE,
                // by the same homes lookup `refer_to_member` makes — the
                // ladder then has nothing to guess at for the common case
                // (an embedded interface, a sibling struct field).
                if matches!(self.types.lookup(self.package, &segment), Home::Tabled { .. })
                    && let Ok(fqn) = fqn::refer(&Form::Item {
                        lang: Language::Go,
                        package: self.package,
                        module: self.module,
                        name: &segment,
                        reach: Reach::Item,
                    })
                {
                    return Resolution::Resolved { fqn, via: Rung::DeclaredHere };
                }
                self.unplaced(&segment, at, Reach::Item)
            }
            Err(_) => self.missed(raw, at, Reason::UnhandledForm, Reach::Item),
        }
    }

    fn refer_to_member(&self, ty: &str, member: &str, at: Node<'_>) -> Resolution {
        let Ok(ty) = super::type_segment(ty) else {
            return self.missed(member, at, Reason::UnhandledForm, Reach::Item);
        };
        if matches!(self.types.lookup(self.package, &ty), Home::Tabled { .. })
            && let Ok(fqn) = fqn::refer(&Form::Member {
                lang: Language::Go,
                package: self.package,
                module: self.module,
                ty: &ty,
                member,
                reach: Reach::Item,
            })
        {
            return Resolution::Resolved { fqn, via: Rung::DeclaredHere };
        }
        Resolution::Unresolved {
            reason: Reason::Unplaced,
            evidence: Evidence {
                name: member.to_string(),
                node_kind: at.kind().to_string(),
                reach: Reach::Item,
                saw: vec![Observation::UnplacedType(format!("{ty}.{member}"))],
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

// Keep FqnError reachable for the declare helpers' signatures.
#[allow(dead_code)]
fn _error_witness(e: fqn::FqnError) -> fqn::FqnError {
    e
}
