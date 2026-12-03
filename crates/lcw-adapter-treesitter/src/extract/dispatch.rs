//! Rust trait dispatch (ADR 0004): every `impl Trait for Type` block is
//! recorded per file at extraction, then each method a repo trait declares
//! gets a `TraitDispatch` edge to the methods of that name in the blocks that
//! implement it. A call through `&dyn Trait` binds to the trait's method, so
//! these edges carry a flow on into the implementations.
//!
//! Precision first (AGENTS.md): the trait must be declared in the repo, in a
//! crate the impl's crate can see, and named unambiguously; a method belongs
//! to a block only when it lies inside the block's lines in the same file.

use std::collections::HashMap;

use lcw_core::{CodeGraph, Edge, EdgeKind, FileFragment, FileId, NodeId, TraitImpl};
use tree_sitter::Node as TsNode;

use super::{field_text, join, node_text, span_of, with_file, CrateMap};

/// The `impl Trait for Type` blocks in a file (nested `mod` blocks
/// included), in source order, with the trait path's generics dropped.
pub(super) fn collect_impls(node: TsNode, text: &str, scope: &str, out: &mut Vec<TraitImpl>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let inner = join(scope, &field_text(child, "name", text));
                    collect_impls(body, text, &inner, out);
                }
            }
            "impl_item" => {
                if let Some(tr) = child.child_by_field_name("trait") {
                    out.push(TraitImpl {
                        module: scope.to_string(),
                        trait_path: trait_path(&node_text(tr, text)),
                        span: span_of(child, FileId(0)),
                    });
                }
            }
            _ => collect_impls(child, text, scope, out),
        }
    }
}

/// `crate::m::Model<T>` -> `m::Model`: generic arguments and relative heads
/// dropped, so the path compares against a trait's module path by suffix.
fn trait_path(written: &str) -> String {
    let plain = written.split('<').next().unwrap_or(written);
    plain
        .split("::")
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "crate" | "self" | "super"))
        .collect::<Vec<_>>()
        .join("::")
}

/// Add a `TraitDispatch` edge from each method of every repo trait to its
/// implementations in `fragments` (see the module docs for the rules).
/// Fragment file ids are remapped through the files `graph` already interned.
pub(super) fn link_trait_impls(graph: &mut CodeGraph, fragments: &[FileFragment], map: &CrateMap) {
    // Trait module path -> its declared methods.
    let mut traits: HashMap<String, Vec<NodeId>> = HashMap::new();
    // File -> methods defined in `impl Trait for Type` blocks.
    let mut impl_methods: HashMap<u32, Vec<NodeId>> = HashMap::new();
    for id in graph.node_ids() {
        let n = graph.node(id);
        if n.flags.in_trait {
            traits.entry(n.module_path.clone()).or_default().push(id);
        } else if n.flags.is_trait_impl {
            impl_methods.entry(n.span.file).or_default().push(id);
        }
    }
    if traits.is_empty() {
        return;
    }
    let mut edges = Vec::new();
    for frag in fragments {
        let file = graph.intern_file(frag.path.clone());
        let (krate, dev) = map.file(file);
        for imp in &frag.impls {
            let Some(decls) = pick_trait(&traits, imp, |id| map.allows(krate, dev, id)) else {
                continue;
            };
            let block = with_file(imp.span, file);
            let inside = impl_methods
                .get(&block.file)
                .into_iter()
                .flatten()
                .filter(|&&m| {
                    let line = graph.node(m).span.start_line;
                    (block.start_line..=block.end_line).contains(&line)
                });
            for &method in inside {
                let name = &graph.node(method).name;
                if let Some(&decl) = decls.iter().find(|&&d| graph.node(d).name == *name) {
                    edges.push((decl, method, graph.node(method).span));
                }
            }
        }
    }
    for (decl, method, site) in edges {
        graph.add_edge(decl, method, Edge::new(EdgeKind::TraitDispatch, site));
    }
}

/// The declared methods of the repo trait `imp` implements: a trait whose
/// module path is or ends with the written path, declared in a crate the
/// impl can see (`visible`). Several candidates resolve nearest-first: one
/// declared in the impl's own module, then one in its crate. A tie at the
/// nearest level that has any binds nothing.
fn pick_trait<'t>(
    traits: &'t HashMap<String, Vec<NodeId>>,
    imp: &TraitImpl,
    visible: impl Fn(NodeId) -> bool,
) -> Option<&'t [NodeId]> {
    if imp.trait_path.is_empty() {
        return None;
    }
    let suffix = format!("::{}", imp.trait_path);
    let cands: Vec<(&str, &[NodeId])> = traits
        .iter()
        .filter(|(path, decls)| {
            (**path == imp.trait_path || path.ends_with(&suffix))
                && decls.first().is_some_and(|&d| visible(d))
        })
        .map(|(path, decls)| (path.as_str(), decls.as_slice()))
        .collect();
    if let [(_, only)] = cands.as_slice() {
        return Some(only);
    }
    let same_module = |p: &str| p.rsplit_once("::").is_some_and(|(m, _)| m == imp.module);
    let same_crate = |p: &str| crate_of(p) == crate_of(&imp.module);
    for near in [&same_module as &dyn Fn(&str) -> bool, &same_crate] {
        let mut hits = cands.iter().filter(|(p, _)| near(p));
        if let Some((_, first)) = hits.next() {
            return hits.next().is_none().then_some(*first);
        }
    }
    None
}

/// A module path's crate: its first segment.
fn crate_of(path: &str) -> &str {
    path.split("::").next().unwrap_or_default()
}
