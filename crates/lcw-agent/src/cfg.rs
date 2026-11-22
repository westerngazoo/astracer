//! `cfg`: the control flow of one function (ADR 0002) for the CLI and the MCP
//! server, with every call in a box linked to its callee in the graph so a
//! front end can jump from a box to the function it calls.

use std::path::PathBuf;

use lcw_core::{CodeGraph, ControlFlow, NodeId, NodeKind};
use serde_json::{json, Map, Value};

use crate::json::{at, with_schema};
use crate::Repo;

/// Why there is no diagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CfgError {
    /// The symbol is external (no source in this repository).
    External,
    /// The definition's file could not be read.
    Unreadable(String),
    /// No builder for this language yet, or the definition is not a function
    /// with a body (a trait method declaration, a moved function).
    Unavailable(String),
}

impl CfgError {
    /// The schema-1 error kind.
    pub fn kind(&self) -> &'static str {
        match self {
            CfgError::External => "external",
            CfgError::Unreadable(_) => "unreadable",
            CfgError::Unavailable(_) => "unavailable",
        }
    }

    pub fn message(&self) -> String {
        match self {
            CfgError::External => "an external symbol has no source in this repository".into(),
            CfgError::Unreadable(m) | CfgError::Unavailable(m) => m.clone(),
        }
    }
}

/// The control flow of graph node `id`, built from its file as it is now.
pub fn control_flow(repo: &Repo, id: NodeId) -> Result<ControlFlow, CfgError> {
    let g = &repo.graph;
    let node = g.node(id);
    if node.kind == NodeKind::External {
        return Err(CfgError::External);
    }
    let file = g
        .file_path(node.span.file())
        .map(|p| {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                repo.root.join(p)
            }
        })
        .ok_or_else(|| CfgError::Unreadable("the definition has no source file".into()))?;
    let source = std::fs::read_to_string(&file)
        .map_err(|e| CfgError::Unreadable(format!("reading {}: {e}", file.display())))?;
    let language = repo.config.adapter.language;
    repo.engine()
        .control_flow(&source, &node.name, node.span.start_line)
        .ok_or_else(|| {
            CfgError::Unavailable(format!(
                "no control-flow diagram for `{}`: not available for {} yet, or not a function with a body in {}",
                node.qualified_name,
                language.cache_suffix(),
                PathBuf::from(&file).display()
            ))
        })
}

/// For each box of `cf`, the graph callees of `id` whose call sites fall in
/// the box's lines, in first-call order. Line-based, so a file edited since
/// the analysis may attach a call to a neighbouring box; external callees are
/// left out (there is nowhere to jump).
pub fn callees_by_box(g: &CodeGraph, id: NodeId, cf: &ControlFlow) -> Vec<Vec<NodeId>> {
    let mut sites: Vec<(u32, NodeId)> = g
        .edges_out(id)
        .filter(|(to, _)| g.node(*to).kind != NodeKind::External)
        .flat_map(|(to, e)| e.sites().map(move |s| (s.start_line, to)))
        .collect();
    sites.sort_unstable_by_key(|(line, to)| (*line, to.0));
    cf.nodes
        .iter()
        .map(|n| {
            let mut out: Vec<NodeId> = Vec::new();
            for &(line, to) in &sites {
                if (n.start_line..=n.end_line).contains(&line) && !out.contains(&to) {
                    out.push(to);
                }
            }
            out
        })
        .collect()
}

/// `cfg` JSON: `{function, at, nodes:[{id, kind, label?, lines, calls?,
/// callees?}], edges:[{from, to, kind, label?}], truncated?}`. Not cut by a
/// token budget: a diagram with missing boxes would lie about its paths
/// (the builder already caps it at 200 boxes).
pub fn control_flow_json(g: &CodeGraph, id: NodeId, cf: &ControlFlow) -> Value {
    let callees = callees_by_box(g, id, cf);
    let nodes: Vec<Value> = cf
        .nodes
        .iter()
        .zip(&callees)
        .map(|(n, cs)| {
            let mut o = Map::new();
            o.insert("id".into(), json!(n.id));
            o.insert(
                "kind".into(),
                serde_json::to_value(n.kind).unwrap_or(Value::Null),
            );
            if !n.label.is_empty() {
                o.insert("label".into(), json!(n.label));
            }
            o.insert("lines".into(), json!([n.start_line, n.end_line]));
            if !n.calls.is_empty() {
                o.insert("calls".into(), json!(n.calls));
            }
            if !cs.is_empty() {
                let list: Vec<Value> = cs
                    .iter()
                    .map(|&c| json!({ "qualified_name": g.node(c).qualified_name, "at": at(g, c) }))
                    .collect();
                o.insert("callees".into(), Value::Array(list));
            }
            Value::Object(o)
        })
        .collect();
    let edges: Vec<Value> = cf
        .edges
        .iter()
        .map(|e| serde_json::to_value(e).unwrap_or(Value::Null))
        .collect();
    let mut o = Map::new();
    o.insert("function".into(), json!(g.node(id).qualified_name));
    let start = at(g, id);
    o.insert("at".into(), json!(format!("{start}-{}", cf.end_line)));
    o.insert("nodes".into(), Value::Array(nodes));
    o.insert("edges".into(), Value::Array(edges));
    if cf.truncated {
        o.insert("truncated".into(), json!(true));
    }
    with_schema(Value::Object(o))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{CfgNode, CfgNodeKind, Edge, EdgeKind, Node, NodeFlags, NodeStats, SourceSpan};

    fn def(g: &mut CodeGraph, qn: &str, line: u32) -> NodeId {
        let f = g.intern_file("src/lib.rs");
        g.add_node(Node {
            id: NodeId(0),
            name: qn.rsplit("::").next().unwrap().into(),
            qualified_name: qn.into(),
            module_path: "crate".into(),
            kind: NodeKind::Function,
            span: SourceSpan::new(f, line, 0, line + 9, 1),
            flags: NodeFlags::default(),
            stats: NodeStats::default(),
        })
    }

    fn boxed(id: u32, start: u32, end: u32) -> CfgNode {
        CfgNode {
            id,
            kind: CfgNodeKind::Block,
            label: String::new(),
            start_line: start,
            end_line: end,
            calls: vec![],
        }
    }

    #[test]
    fn calls_are_linked_to_the_boxes_whose_lines_hold_their_sites() {
        let mut g = CodeGraph::new();
        let f = def(&mut g, "crate::f", 1);
        let load = def(&mut g, "crate::load", 20);
        let save = def(&mut g, "crate::save", 30);
        let ext = g.intern_node("std::fs::read", || Node::external("std::fs::read"));
        let file = g.node(f).span.file();
        let site = |l| SourceSpan::new(file, l, 4, l, 9);
        g.add_edge(f, load, Edge::new(EdgeKind::DirectCall, site(3)));
        g.add_edge(f, load, Edge::new(EdgeKind::DirectCall, site(7)));
        g.add_edge(f, save, Edge::new(EdgeKind::DirectCall, site(7)));
        g.add_edge(f, ext, Edge::new(EdgeKind::Unresolved, site(3)));
        let cf = ControlFlow {
            function: "f".into(),
            start_line: 1,
            end_line: 10,
            nodes: vec![
                boxed(0, 1, 1),
                boxed(1, 10, 10),
                boxed(2, 2, 4),
                boxed(3, 6, 8),
            ],
            edges: vec![],
            truncated: false,
        };
        let by_box = callees_by_box(&g, f, &cf);
        assert_eq!(by_box, vec![vec![], vec![], vec![load], vec![load, save]]);

        let v = control_flow_json(&g, f, &cf);
        assert_eq!(v["function"], "crate::f");
        assert_eq!(v["nodes"][3]["callees"][1]["qualified_name"], "crate::save");
        assert_eq!(v["nodes"][3]["lines"], json!([6, 8]));
        assert!(v["nodes"][0].get("callees").is_none(), "{v}");
        assert!(v.get("truncated").is_none());
    }
}
