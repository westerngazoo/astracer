//! Rust `pub use` items (ADR 0001 step 3a): what each module adds to its
//! public surface, recorded per file so a query can answer "what does this
//! crate expose?" for a facade whose `lib.rs` has no functions of its own.
//!
//! Only fully `pub` uses at module level count. A private or `pub(crate)` use
//! is an import, and a `use` inside a function body is local to it.
//!
//! At resolution (ADR 0001 step 3b) a call path written through a facade
//! (`svc::compute()` with `pub use model::compute;` in `svc`) is rewritten to
//! the path it re-exports. A rewrite only counts when it lands exactly on a
//! definition, so a glob never invents a name its target does not declare.

use std::collections::{HashMap, HashSet};

use lcw_core::{CrateIdx, FileId, ReExport};
use tree_sitter::Node as TsNode;

use super::{field_text, join, node_text, span_of, CallerScope};

/// Longest chain of re-exports followed (`a` re-exports `b::f`, which
/// re-exports `c::f`, ...). Like alias chains, a longer one is more likely a
/// loop than a real facade.
const MAX_EXPORT_HOPS: usize = 4;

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

/// Every `pub use` in the analyzed sources, by the module that declares it.
#[derive(Default)]
pub(super) struct ExportTable {
    by_module: HashMap<String, Vec<ExportDef>>,
}

struct ExportDef {
    /// The exposed name, or `*` for a glob.
    name: String,
    target: String,
    krate: Option<CrateIdx>,
}

impl ExportTable {
    /// Record `export` (target already anchored) as declared in `krate`.
    pub(super) fn add(&mut self, export: &ReExport, krate: Option<CrateIdx>) {
        self.by_module
            .entry(export.module.clone())
            .or_default()
            .push(ExportDef {
                name: export.name.clone(),
                target: export.target.clone(),
                krate,
            });
    }

    /// The paths `path` stands for through re-exports declared in crates
    /// the caller can see, nearest first: each hop rewrites the longest
    /// module prefix that re-exports the next segment, up to
    /// [`MAX_EXPORT_HOPS`] hops, never revisiting a path (a loop ends the
    /// walk). A leading `crate::` is the caller's own crate root. Empty when
    /// no visible re-export applies. The caller decides which result, if
    /// any, names a definition.
    pub(super) fn rewrites(&self, path: &str, scope: &CallerScope) -> Vec<String> {
        let start = match path.strip_prefix("crate::") {
            Some(rest) => {
                let root = scope.module.split("::").next().unwrap_or_default();
                format!("{root}::{rest}")
            }
            None => path.to_string(),
        };
        let mut seen = HashSet::from([start.clone()]);
        let mut frontier = vec![start];
        let mut out = Vec::new();
        for _ in 0..MAX_EXPORT_HOPS {
            let mut next = Vec::new();
            for current in &frontier {
                for rewritten in self.one_hop(current, scope) {
                    if seen.insert(rewritten.clone()) {
                        out.push(rewritten.clone());
                        next.push(rewritten);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        out
    }

    /// Every rewrite of `path` by one visible re-export, longest module
    /// prefix first.
    fn one_hop(&self, path: &str, scope: &CallerScope) -> Vec<String> {
        let segs: Vec<&str> = path.split("::").collect();
        let mut out = Vec::new();
        for k in (1..segs.len()).rev() {
            let Some(defs) = self.by_module.get(&segs[..k].join("::")) else {
                continue;
            };
            let (name, rest) = (segs[k], &segs[k + 1..]);
            for def in defs.iter().filter(|d| scope.sees_crate(d.krate)) {
                let head = if def.name == name {
                    def.target.clone()
                } else if def.name == "*" {
                    format!("{}::{name}", def.target)
                } else {
                    continue;
                };
                out.push(
                    std::iter::once(head.as_str())
                        .chain(rest.iter().copied())
                        .collect::<Vec<_>>()
                        .join("::"),
                );
            }
        }
        out
    }
}
