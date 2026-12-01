//! What a module exposes: its own public functions and types plus what it
//! re-exports with `pub use` (ADR 0001 step 3b). This is the "start here"
//! view of a facade crate whose `lib.rs` is only re-exports, where the call
//! graph alone has nothing to show.

use std::collections::HashSet;

use lcw_core::{CodeGraph, NodeId, NodeKind, ReExport, SourceSpan};
use serde::{Deserialize, Serialize};

/// Longest `pub use` chain followed (`a` re-exports `b::X`, which `b`
/// re-exports from `c`...). Deeper chains are reported as plain items.
const MAX_HOPS: usize = 4;

/// What an exposed name turned out to be in the graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKind {
    /// A function or method node.
    Function,
    /// A type with methods in the graph (its functions are its methods).
    Type,
    /// A module with functions in the graph, counted over its whole subtree.
    Module,
    /// Something the graph has no functions for: a type alias, a macro, a
    /// type without methods, or an item of another library.
    Item,
}

impl ApiKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ApiKind::Function => "function",
            ApiKind::Type => "type",
            ApiKind::Module => "module",
            ApiKind::Item => "item",
        }
    }
}

/// One exposed name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiItem {
    /// The name callers use (`physics` for `pub use garust_physics as physics`).
    pub name: String,
    /// Where it lives: a function's qualified name, a type's or module's
    /// path, or the re-export target as written for an [`ApiKind::Item`].
    pub path: String,
    pub kind: ApiKind,
    /// Where to jump for it: the function itself, or the first function of
    /// a type or module (in graph order). `None` for an [`ApiKind::Item`].
    pub node: Option<NodeId>,
    /// Functions behind the name: 1 for a function, a type's methods, a
    /// module subtree's functions, 0 for an item.
    pub functions: usize,
    /// The `pub use` that exposes it; `None` for the module's own items.
    pub via: Option<SourceSpan>,
}

/// A module's public surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicApi {
    pub module: String,
    /// Re-exports in source order (globs expanded in place), then the
    /// module's own public types and functions by name. Names are unique;
    /// the first one wins.
    pub items: Vec<ApiItem>,
}

/// The public API of `module` (a module path such as `garust_core`,
/// `garust_core::pga`, or `crate` for a package at the repository root).
///
/// Returns `None` when the graph knows nothing of `module`: no function in
/// or under it and no re-export from it.
pub fn public_api(graph: &CodeGraph, module: &str) -> Option<PublicApi> {
    let known = graph.exports().iter().any(|e| e.module == module)
        || graph
            .nodes()
            .any(|n| n.kind != NodeKind::External && in_subtree(&n.module_path, module));
    if !known {
        return None;
    }
    let mut out = Collector::default();
    out.reexports(graph, module, 0);
    for item in own_items(graph, module) {
        out.push(item);
    }
    Some(PublicApi {
        module: module.to_string(),
        items: out.items,
    })
}

/// The modules that have a public API to ask about: every crate root
/// (first path segment of a definition) and every module with re-exports,
/// sorted.
pub fn api_modules(graph: &CodeGraph) -> Vec<String> {
    let mut all: Vec<String> = graph
        .nodes()
        .filter(|n| n.kind != NodeKind::External && !n.module_path.is_empty())
        .map(|n| n.module_path.split("::").next().unwrap_or("").to_string())
        .chain(graph.exports().iter().map(|e| e.module.clone()))
        .collect();
    all.sort();
    all.dedup();
    all
}

#[derive(Default)]
struct Collector {
    items: Vec<ApiItem>,
    names: HashSet<String>,
    /// Modules whose re-exports are being expanded: a glob loop stops here.
    expanding: HashSet<String>,
}

impl Collector {
    fn push(&mut self, item: ApiItem) {
        if self.names.insert(item.name.clone()) {
            self.items.push(item);
        }
    }

    /// `module`'s re-exports, globs expanded into the glob target's own
    /// items and re-exports.
    fn reexports(&mut self, graph: &CodeGraph, module: &str, depth: usize) {
        if depth > MAX_HOPS || !self.expanding.insert(module.to_string()) {
            return;
        }
        let exports: Vec<&ReExport> = graph
            .exports()
            .iter()
            .filter(|e| e.module == module)
            .collect();
        for e in exports {
            if e.name == "*" {
                // A glob back into a module being expanded (`a` re-exports
                // `b::*`, `b` re-exports `a::*`) adds nothing new.
                if self.expanding.contains(&e.target) {
                    continue;
                }
                let before = self.items.len();
                self.reexports(graph, &e.target, depth + 1);
                for item in own_items(graph, &e.target) {
                    self.push(item);
                }
                for item in &mut self.items[before..] {
                    item.via = Some(e.span);
                }
            } else {
                let mut item = classify(graph, &e.target);
                item.name = e.name.clone();
                item.via = Some(e.span);
                self.push(item);
            }
        }
        self.expanding.remove(module);
    }
}

/// What `path` is, following `pub use` chains: a function, a type or module
/// with functions, else an item.
fn classify(graph: &CodeGraph, path: &str) -> ApiItem {
    let mut current = path.to_string();
    for _ in 0..=MAX_HOPS {
        if let Some(item) = in_graph(graph, &current) {
            return item;
        }
        // `b::X` where `b` itself re-exports `X` from elsewhere.
        let Some((parent, name)) = current.rsplit_once("::") else {
            break;
        };
        let next = graph
            .exports()
            .iter()
            .find(|e| e.module == parent && e.name == name)
            .map(|e| e.target.clone());
        match next {
            Some(t) if t != current => current = t,
            _ => break,
        }
    }
    ApiItem {
        name: last(path).to_string(),
        path: path.to_string(),
        kind: ApiKind::Item,
        node: None,
        functions: 0,
        via: None,
    }
}

/// `path` as a function, a type or a module of the graph, if it is one.
fn in_graph(graph: &CodeGraph, path: &str) -> Option<ApiItem> {
    let item = |kind, node, functions| ApiItem {
        name: last(path).to_string(),
        path: path.to_string(),
        kind,
        node,
        functions,
        via: None,
    };
    if let Some(id) = graph.node_by_qualified(path) {
        if graph.node(id).kind != NodeKind::External {
            return Some(item(ApiKind::Function, Some(id), 1));
        }
    }
    let mut under = graph
        .nodes()
        .filter(|n| n.kind != NodeKind::External && in_subtree(&n.module_path, path));
    let first = under.next()?.id;
    let count = 1 + under.count();
    let kind = if is_type_name(last(path)) {
        ApiKind::Type
    } else {
        ApiKind::Module
    };
    Some(item(kind, Some(first), count))
}

/// `module`'s own public free functions and the types declared directly in
/// it that have a public method, types first, each group by name. Tests are
/// not API.
fn own_items(graph: &CodeGraph, module: &str) -> Vec<ApiItem> {
    let mut types: Vec<ApiItem> = Vec::new();
    let mut fns: Vec<ApiItem> = Vec::new();
    let mut seen_types = HashSet::new();
    for n in graph.nodes() {
        if n.kind == NodeKind::External || !n.flags.is_pub || n.flags.is_test {
            continue;
        }
        if n.module_path == module && !is_type_name(last(&n.module_path)) {
            fns.push(ApiItem {
                name: n.name.clone(),
                path: n.qualified_name.clone(),
                kind: ApiKind::Function,
                node: Some(n.id),
                functions: 1,
                via: None,
            });
        } else if let Some((parent, ty)) = n.module_path.rsplit_once("::") {
            if parent == module && is_type_name(ty) && seen_types.insert(ty.to_string()) {
                if let Some(t) = in_graph(graph, &n.module_path) {
                    types.push(t);
                }
            }
        }
    }
    types.sort_by(|a, b| a.name.cmp(&b.name));
    fns.sort_by(|a, b| a.name.cmp(&b.name));
    types.extend(fns);
    types
}

fn in_subtree(module_path: &str, root: &str) -> bool {
    module_path == root
        || module_path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with("::"))
}

fn last(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// Rust's naming convention, the same test Layer 1 uses for associated
/// functions (`lcw-adapter-treesitter`'s `is_associated`): a capitalized
/// path segment is a type, a lowercase one a module.
fn is_type_name(segment: &str) -> bool {
    segment.chars().next().is_some_and(char::is_uppercase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{def, plain};
    use lcw_core::NodeFlags;

    fn pub_fn() -> NodeFlags {
        NodeFlags {
            is_pub: true,
            ..Default::default()
        }
    }

    fn export(g: &mut CodeGraph, module: &str, name: &str, target: &str, line: u32) {
        let f = g.intern_file("src/lib.rs");
        g.add_export(ReExport {
            module: module.into(),
            name: name.into(),
            target: target.into(),
            span: SourceSpan::new(f, line, 0, line, 30),
        });
    }

    /// A garust-like workspace: a facade crate (`crate`) re-exporting from a
    /// core crate, a physics crate and a geometry crate that re-exports its
    /// own submodule's type.
    fn facade() -> CodeGraph {
        let mut g = CodeGraph::new();
        let core = "crates/core/src/lib.rs";
        def(
            &mut g,
            "garust_core::Multivector::basis",
            core,
            10,
            pub_fn(),
        );
        def(&mut g, "garust_core::Multivector::norm", core, 20, pub_fn());
        def(&mut g, "garust_core::helper", core, 30, pub_fn());
        plain(&mut g, "garust_core::private_fn", core, 40);
        let test = NodeFlags {
            is_pub: true,
            is_test: true,
            ..Default::default()
        };
        def(&mut g, "garust_core::test_helper", core, 50, test);
        def(
            &mut g,
            "garust_core::pga::point",
            "crates/core/src/pga.rs",
            5,
            pub_fn(),
        );
        def(
            &mut g,
            "garust_physics::RigidBody::new",
            "crates/physics/src/lib.rs",
            5,
            pub_fn(),
        );
        def(
            &mut g,
            "garust_physics::world::step",
            "crates/physics/src/world.rs",
            5,
            pub_fn(),
        );
        def(
            &mut g,
            "garust_geo::motor::Motor::identity",
            "crates/geo/src/motor.rs",
            5,
            pub_fn(),
        );
        def(&mut g, "crate::facade_fn", "src/lib.rs", 90, pub_fn());
        export(&mut g, "garust_geo", "Motor", "garust_geo::motor::Motor", 3);
        export(
            &mut g,
            "crate",
            "Multivector",
            "garust_core::Multivector",
            1,
        );
        export(&mut g, "crate", "physics", "garust_physics", 2);
        export(
            &mut g,
            "crate",
            "define_algebra",
            "garust_core::define_algebra",
            3,
        );
        export(&mut g, "crate", "*", "garust_core::pga", 4);
        export(&mut g, "crate", "Motor", "garust_geo::Motor", 5);
        g
    }

    fn rows(api: &PublicApi) -> Vec<(&str, &str, ApiKind, usize, Option<u32>)> {
        api.items
            .iter()
            .map(|i| {
                (
                    i.name.as_str(),
                    i.path.as_str(),
                    i.kind,
                    i.functions,
                    i.via.map(|s| s.start_line),
                )
            })
            .collect()
    }

    #[test]
    fn a_facade_exposes_what_it_re_exports_then_its_own_items() {
        let g = facade();
        let api = public_api(&g, "crate").expect("facade is known");
        assert_eq!(
            rows(&api),
            vec![
                (
                    "Multivector",
                    "garust_core::Multivector",
                    ApiKind::Type,
                    2,
                    Some(1)
                ),
                ("physics", "garust_physics", ApiKind::Module, 2, Some(2)),
                (
                    "define_algebra",
                    "garust_core::define_algebra",
                    ApiKind::Item,
                    0,
                    Some(3)
                ),
                (
                    "point",
                    "garust_core::pga::point",
                    ApiKind::Function,
                    1,
                    Some(4)
                ),
                // `garust_geo::Motor` is itself a re-export of `motor::Motor`.
                (
                    "Motor",
                    "garust_geo::motor::Motor",
                    ApiKind::Type,
                    1,
                    Some(5)
                ),
                ("facade_fn", "crate::facade_fn", ApiKind::Function, 1, None),
            ]
        );
        let point = &api.items[3];
        assert_eq!(point.node, g.node_by_qualified("garust_core::pga::point"));
        // A type jumps to its first method; an item has nowhere to go.
        assert_eq!(
            api.items[0].node,
            g.node_by_qualified("garust_core::Multivector::basis")
        );
        assert_eq!(api.items[2].node, None);
    }

    #[test]
    fn own_items_skip_private_and_test_functions() {
        let g = facade();
        let api = public_api(&g, "garust_core").unwrap();
        assert_eq!(
            rows(&api),
            vec![
                (
                    "Multivector",
                    "garust_core::Multivector",
                    ApiKind::Type,
                    2,
                    None
                ),
                ("helper", "garust_core::helper", ApiKind::Function, 1, None),
            ]
        );
    }

    #[test]
    fn an_unknown_module_has_no_api() {
        let g = facade();
        assert_eq!(public_api(&g, "nope"), None);
        // A prefix of a real module name is not that module.
        assert_eq!(public_api(&g, "garust"), None);
    }

    #[test]
    fn glob_cycles_terminate_and_names_stay_unique() {
        let mut g = CodeGraph::new();
        def(&mut g, "a::f", "a.rs", 1, pub_fn());
        def(&mut g, "b::f", "b.rs", 1, pub_fn());
        def(&mut g, "b::g", "b.rs", 5, pub_fn());
        export(&mut g, "a", "*", "b", 1);
        export(&mut g, "b", "*", "a", 1);
        export(&mut g, "a", "g", "b::g", 2);
        let api = public_api(&g, "a").unwrap();
        let names: Vec<&str> = api.items.iter().map(|i| i.name.as_str()).collect();
        // `b`'s glob back into `a` stops; `f` comes from the glob first, so
        // `a`'s own `f` does not repeat; `g` appears once.
        assert_eq!(names, vec!["f", "g"]);
        assert_eq!(api.items[0].path, "b::f");
    }

    #[test]
    fn api_modules_lists_crate_roots_and_re_exporting_modules() {
        let g = facade();
        assert_eq!(
            api_modules(&g),
            vec!["crate", "garust_core", "garust_geo", "garust_physics"]
        );
    }
}
