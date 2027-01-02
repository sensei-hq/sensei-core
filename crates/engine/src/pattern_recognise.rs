//! Code-graph design-pattern recognisers — the pure core of M10
//! (sensei-core#103). Deterministic structural heuristics over graph
//! facts (types, methods, implements/extends edges): no LLM, no DB.
//! The analyze pass feeds facts read from the graph; detections land
//! in `inference.detected_patterns` through the existing upsert.
//!
//! Each detector names a conservative signature and reports the types
//! evidencing it. A signature is deliberately narrow — a false
//! "pattern" suggestion is worse than a missed one, because every
//! detection becomes a recommendation surface.

/// One method fact as the graph reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct MethodFact {
    pub name: String,
    pub is_static: bool,
}

/// One type (class/interface/enum…) fact.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeFact {
    pub name: String,
    /// `class`, `interface`, `trait`, `struct`, …
    pub kind: String,
    pub methods: Vec<MethodFact>,
    /// Interface/trait names this type implements.
    pub implements: Vec<String>,
    /// Parent type name, when the graph reports one.
    pub extends: Option<String>,
}

/// One recognised design-pattern use.
#[derive(Debug, Clone, PartialEq)]
pub struct RecognisedPattern {
    /// Pattern family name (`repository`, `factory`, `singleton`,
    /// `observer`, `strategy`).
    pub family: &'static str,
    /// Types evidencing the pattern (instances).
    pub instances: Vec<String>,
    /// 0.0–1.0 heuristic confidence from signature strength.
    pub confidence: f64,
}

fn ends_with_ci(name: &str, suffix: &str) -> bool {
    name.len() >= suffix.len() && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn method_named<'a>(t: &'a TypeFact, name: &str) -> Option<&'a MethodFact> {
    t.methods.iter().find(|m| m.name.eq_ignore_ascii_case(name))
}

fn method_starting<'a>(t: &'a TypeFact, prefixes: &[&str]) -> Option<&'a MethodFact> {
    t.methods.iter().find(|m| {
        let lower = m.name.to_ascii_lowercase();
        prefixes.iter().any(|p| lower.starts_with(p))
    })
}

/// Repository: a `*Repository` type exposing at least two CRUD-shaped
/// methods (create/save/store/find/get/list/query/delete/remove/update).
fn detect_repository(types: &[TypeFact]) -> Vec<RecognisedPattern> {
    const CRUD: [&str; 10] =
        ["create", "save", "store", "find", "get", "list", "query", "delete", "remove", "update"];
    types
        .iter()
        .filter(|t| t.kind != "interface" && ends_with_ci(&t.name, "Repository"))
        .filter_map(|t| {
            let hits = t
                .methods
                .iter()
                .filter(|m| {
                    let lower = m.name.to_ascii_lowercase();
                    CRUD.iter().any(|c| lower.starts_with(c))
                })
                .count();
            (hits >= 2).then(|| RecognisedPattern {
                family: "repository",
                instances: vec![t.name.clone()],
                confidence: (0.5 + 0.1 * hits as f64).min(0.95),
            })
        })
        .collect()
}

/// Factory: a `*Factory` type, or a type with a static
/// `create*`/`make*`/`build*`/`from_*` entry point.
fn detect_factory(types: &[TypeFact]) -> Vec<RecognisedPattern> {
    types
        .iter()
        .filter_map(|t| {
            let named = ends_with_ci(&t.name, "Factory");
            let entry = t.methods.iter().any(|m| {
                m.is_static
                    && ["create", "make", "build", "from_"].iter().any(|p| {
                        let lower = m.name.to_ascii_lowercase();
                        lower.starts_with(p)
                    })
            });
            (named || entry).then(|| RecognisedPattern {
                family: "factory",
                instances: vec![t.name.clone()],
                confidence: if named && entry { 0.9 } else { 0.7 },
            })
        })
        .collect()
}

/// Singleton: a static `get_instance`/`instance` accessor on the type.
fn detect_singleton(types: &[TypeFact]) -> Vec<RecognisedPattern> {
    types
        .iter()
        .filter(|t| t.kind != "interface")
        .filter_map(|t| {
            let accessor = ["get_instance", "getinstance", "instance", "shared"]
                .iter()
                .any(|n| method_named(t, n).is_some_and(|m| m.is_static));
            accessor.then(|| RecognisedPattern {
                family: "singleton",
                instances: vec![t.name.clone()],
                confidence: 0.75,
            })
        })
        .collect()
}

/// Observer: a type that lets others subscribe
/// (`add*listener`/`register*observer`/`subscribe*`) or fan out
/// (`notify*`/`emit*`/`publish*`).
fn detect_observer(types: &[TypeFact]) -> Vec<RecognisedPattern> {
    types
        .iter()
        .filter_map(|t| {
            let subscribes = method_starting(
                t,
                &["add_listener", "register_observer", "subscribe", "add_observer", "on_"],
            );
            let fans_out = method_starting(t, &["notify", "emit", "publish", "fire"]);
            let both = subscribes.is_some() && fans_out.is_some();
            let either = subscribes.is_some() || fans_out.is_some();
            either.then(|| RecognisedPattern {
                family: "observer",
                instances: vec![t.name.clone()],
                confidence: if both { 0.85 } else { 0.6 },
            })
        })
        .collect()
}

/// Strategy: an interface/trait with at least two implementing types.
fn detect_strategy(types: &[TypeFact]) -> Vec<RecognisedPattern> {
    let mut out = Vec::new();
    for t in types.iter().filter(|t| t.kind == "interface" || t.kind == "trait") {
        let impls: Vec<String> = types
            .iter()
            .filter(|c| c.implements.iter().any(|i| i == &t.name))
            .map(|c| c.name.clone())
            .collect();
        if impls.len() >= 2 {
            out.push(RecognisedPattern { family: "strategy", instances: impls, confidence: 0.8 });
        }
    }
    out
}

/// Run every recogniser over the graph facts. Pure and deterministic:
/// same facts in, same detections out (sorted by family for stable
/// downstream upserts).
pub fn detect_design_patterns(types: &[TypeFact]) -> Vec<RecognisedPattern> {
    let mut out = Vec::new();
    out.extend(detect_repository(types));
    out.extend(detect_factory(types));
    out.extend(detect_singleton(types));
    out.extend(detect_observer(types));
    out.extend(detect_strategy(types));
    out.sort_by(|a, b| a.family.cmp(b.family).then(a.instances.cmp(&b.instances)));
    out
}

/// Instance-count threshold at which a consistently-used derived
/// pattern (`suggested`) auto-promotes to `rule`. A user-overridden
/// pattern (lifecycle `gap` — marked not-a-pattern) never promotes.
pub const DERIVED_AUTO_PROMOTE_MIN_INSTANCES: i32 = 5;

/// Whether a derived pattern should auto-promote given its lifecycle
/// and instance count. Manual promotion (the recommendation flow)
/// remains available regardless of this predicate.
pub fn derived_auto_promote_eligible(lifecycle: &str, instance_count: i32) -> bool {
    lifecycle == "suggested" && instance_count >= DERIVED_AUTO_PROMOTE_MIN_INSTANCES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(name: &str) -> MethodFact {
        MethodFact { name: name.into(), is_static: false }
    }
    fn static_method(name: &str) -> MethodFact {
        MethodFact { name: name.into(), is_static: true }
    }
    fn class(name: &str, methods: Vec<MethodFact>) -> TypeFact {
        TypeFact {
            name: name.into(),
            kind: "class".into(),
            methods,
            implements: vec![],
            extends: None,
        }
    }

    #[test]
    fn detects_repository_factory_singleton_observer_and_strategy() {
        let types = vec![
            class("UserRepository", vec![method("findById"), method("save"), method("delete")]),
            class("WidgetFactory", vec![static_method("createWidget")]),
            class("Config", vec![static_method("get_instance")]),
            class("EventBus", vec![method("subscribe"), method("notifyAll")]),
            TypeFact {
                name: "PricingStrategy".into(),
                kind: "interface".into(),
                methods: vec![],
                implements: vec![],
                extends: None,
            },
            TypeFact { implements: vec!["PricingStrategy".into()], ..class("FlatPricing", vec![]) },
            TypeFact {
                implements: vec!["PricingStrategy".into()],
                ..class("TieredPricing", vec![])
            },
            // Noise that must NOT fire:
            class("RepositoryHelper", vec![method("save")]), // name suffix, only 1 CRUD
            class("PlainService", vec![method("run")]),
        ];
        let found = detect_design_patterns(&types);
        let families: Vec<&str> = found.iter().map(|p| p.family).collect();
        assert_eq!(families, ["factory", "observer", "repository", "singleton", "strategy"]);
        let strategy = found.iter().find(|p| p.family == "strategy").unwrap();
        assert_eq!(strategy.instances, ["FlatPricing", "TieredPricing"]);
    }

    #[test]
    fn design_patterns_detected_from_a_large_graph() {
        // M10 scale: >1000 type facts; recognisers still find the
        // handful of real pattern uses buried in filler types.
        let mut types: Vec<TypeFact> =
            (0..1005).map(|i| class(&format!("Filler{i}"), vec![method("work")])).collect();
        types.push(class("OrderRepository", vec![method("create"), method("findAll")]));
        types.push(TypeFact {
            name: "Notifier".into(),
            kind: "interface".into(),
            methods: vec![],
            implements: vec![],
            extends: None,
        });
        types.push(TypeFact {
            implements: vec!["Notifier".into()],
            ..class("EmailNotifier", vec![])
        });
        types
            .push(TypeFact { implements: vec!["Notifier".into()], ..class("SmsNotifier", vec![]) });
        assert!(types.len() > 1000);
        let found = detect_design_patterns(&types);
        assert!(found.iter().any(|p| p.family == "repository"));
        assert!(found.iter().any(|p| p.family == "strategy"));
        assert_eq!(found.len(), 2, "filler types produce no false patterns: {found:?}");
    }

    #[test]
    fn derived_patterns_auto_promote_after_consistent_usage() {
        assert!(!derived_auto_promote_eligible("suggested", 4), "below threshold");
        assert!(derived_auto_promote_eligible("suggested", 5), "consistent usage promotes");
        assert!(!derived_auto_promote_eligible("gap", 50), "user override (gap) never promotes");
        assert!(!derived_auto_promote_eligible("rule", 50), "already a rule");
    }
}
