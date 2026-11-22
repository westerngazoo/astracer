//! Rust `pub use` items (ADR 0001 step 3a): what each module adds to its
//! public surface, recorded per file so a query can answer "what does this
//! crate expose?" for a facade whose `lib.rs` has no functions of its own.
//!
//! Only fully `pub` uses at module level count. A private or `pub(crate)` use
//! is an import, and a `use` inside a function body is local to it.

use std::collections::HashSet;

use lcw_core::{FileId, ReExport};
use tree_sitter::Node as TsNode;

use super::{field_text, join, node_text, span_of};

/// The `pub use` items declared at module level in a file (nested `mod`
/// blocks included), in source order, with absolute targets.
pub(super) fn collect_exports(node: TsNode, text: &str, scope: &str, out: &mut Vec<ReExport>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let inner = join(scope, &field_text(child, "name", text));
                    collect_exports(body, text, &inner, out);
                }
            }
            "use_declaration" if is_fully_pub(child, text) => {
                let Some(arg) = child.child_by_field_name("argument") else {
                    continue;
                };
                let mut items = Vec::new();
                flatten(arg, text, &[], &mut items);
                for (name, path) in items {
                    if let Some(target) = absolute(&path, scope) {
                        out.push(ReExport {
                            module: scope.to_string(),
                            name,
                            target,
                            span: span_of(child, FileId(0)),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

/// `pub` exactly: `pub(crate)`, `pub(super)` and `pub(in path)` restrict the
/// item to part of the crate, so it is not public API.
fn is_fully_pub(decl: TsNode, text: &str) -> bool {
    let mut cursor = decl.walk();
    let vis = decl
        .named_children(&mut cursor)
        .find(|c| c.kind() == "visibility_modifier");
    vis.is_some_and(|v| node_text(v, text).trim() == "pub")
}

/// Every `(exposed name, path segments)` a use tree brings in. A glob is
/// named `*` and its path is the module it expands.
fn flatten(node: TsNode, text: &str, prefix: &[String], out: &mut Vec<(String, Vec<String>)>) {
    match node.kind() {
        "use_as_clause" => {
            let (Some(path), Some(alias)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("alias"),
            ) else {
                return;
            };
            out.push((
                node_text(alias, text),
                extend(prefix, &node_text(path, text)),
            ));
        }
        "scoped_use_list" => {
            let inner = match node.child_by_field_name("path") {
                Some(p) => extend(prefix, &node_text(p, text)),
                None => prefix.to_vec(),
            };
            if let Some(list) = node.child_by_field_name("list") {
                flatten(list, text, &inner, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for item in node.named_children(&mut cursor) {
                flatten(item, text, prefix, out);
            }
        }
        "use_wildcard" => {
            let mut cursor = node.walk();
            let path = match node.named_children(&mut cursor).next() {
                Some(p) => extend(prefix, &node_text(p, text)),
                None => prefix.to_vec(),
            };
            out.push(("*".into(), path));
        }
        // `a::{self}` re-exports `a` itself.
        "self" if !prefix.is_empty() => {
            out.push((prefix[prefix.len() - 1].clone(), prefix.to_vec()));
        }
        "identifier" | "scoped_identifier" | "crate" | "self" | "super" | "metavariable" => {
            let path = extend(prefix, &node_text(node, text));
            if let Some(name) = path.last() {
                out.push((name.clone(), path.clone()));
            }
        }
        _ => {}
    }
}

/// `prefix` followed by the segments of `path` (a leading `::` dropped).
fn extend(prefix: &[String], path: &str) -> Vec<String> {
    let mut segs = prefix.to_vec();
    segs.extend(
        path.split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
    );
    segs
}

/// `path` made absolute against `module`: `crate::` is the crate root,
/// `self::` the module and each `super::` one level up. `None` when a
/// `super` climbs above the crate root (it names nothing) or nothing is left.
fn absolute(path: &[String], module: &str) -> Option<String> {
    let here: Vec<&str> = module.split("::").collect();
    let (base, rest): (Vec<&str>, &[String]) = match path.first().map(String::as_str) {
        Some("crate") => (here[..1].to_vec(), &path[1..]),
        Some("self") => (here.clone(), &path[1..]),
        Some("super") => {
            let ups = path.iter().take_while(|s| *s == "super").count();
            if ups >= here.len() {
                return None;
            }
            (here[..here.len() - ups].to_vec(), &path[ups..])
        }
        _ => (Vec::new(), path),
    };
    let full: Vec<&str> = base
        .into_iter()
        .chain(rest.iter().map(String::as_str))
        .collect();
    (!full.is_empty()).then(|| full.join("::"))
}

/// Every module path of the analyzed code (each prefix of a definition's
/// module path) and the crate roots among them, to anchor relative `use`
/// paths after extraction.
pub(super) struct ModuleIndex {
    modules: HashSet<String>,
    roots: HashSet<String>,
}

impl ModuleIndex {
    pub(super) fn new<'a>(module_paths: impl Iterator<Item = &'a str>) -> Self {
        let mut modules = HashSet::new();
        let mut roots = HashSet::new();
        for path in module_paths.filter(|p| !p.is_empty()) {
            let segs: Vec<&str> = path.split("::").collect();
            roots.insert(segs[0].to_string());
            for end in 1..=segs.len() {
                modules.insert(segs[..end].join("::"));
            }
        }
        ModuleIndex { modules, roots }
    }

    /// `target` as written in `module`, anchored the way Rust 2018 resolves
    /// a `use` path: a head that is a crate root stays as is, a head naming a
    /// submodule of `module` is prefixed with `module`, anything else (an
    /// external crate) stays as is.
    pub(super) fn anchor(&self, module: &str, target: &str) -> String {
        let head = target.split("::").next().unwrap_or(target);
        if self.roots.contains(head) {
            return target.to_string();
        }
        if self.modules.contains(&format!("{module}::{head}")) {
            return format!("{module}::{target}");
        }
        target.to_string()
    }
}
