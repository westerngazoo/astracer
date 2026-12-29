//! `cfg`: the control flow of one function (ADR 0002) for the CLI and the MCP
//! server, with every call in a box linked to its callee in the graph so a
//! front end can jump from a box to the function it calls.

use std::path::PathBuf;

use lcw_core::{
    CfgCallee, CfgNodeKind, CfgViewNode, CodeGraph, ControlFlow, ControlFlowView, NodeId, NodeKind,
};
use serde_json::Value;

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
/// left out (there is nowhere to jump), and so are the start and end boxes,
/// whose lines are the signature's and the closing brace's.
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
            if matches!(n.kind, CfgNodeKind::Entry | CfgNodeKind::Exit) {
                return out;
            }
            for &(line, to) in &sites {
                if (n.start_line..=n.end_line).contains(&line) && !out.contains(&to) {
                    out.push(to);
                }
            }
            out
        })
        .collect()
}

/// The front-end view of `cf` (graph node `id`): every box with its graph
/// callees (see [`callees_by_box`]).
pub fn control_flow_view(g: &CodeGraph, id: NodeId, cf: &ControlFlow) -> ControlFlowView {
    let callees = callees_by_box(g, id, cf);
    let nodes = cf
        .nodes
        .iter()
        .zip(callees)
        .map(|(n, cs)| CfgViewNode {
            id: n.id,
            kind: n.kind,
            label: n.label.clone(),
            lines: [n.start_line, n.end_line],
            calls: n.calls.clone(),
            callees: cs
                .into_iter()
                .map(|c| CfgCallee {
                    qualified_name: g.node(c).qualified_name.clone(),
                    at: at(g, c),
                })
                .collect(),
        })
        .collect();
    ControlFlowView {
        function: g.node(id).qualified_name.clone(),
        at: format!("{}-{}", at(g, id), cf.end_line),
        nodes,
        edges: cf.edges.clone(),
        truncated: cf.truncated,
    }
}

/// `cfg` JSON: a schema-1 [`ControlFlowView`], whole.
pub fn control_flow_json(g: &CodeGraph, id: NodeId, cf: &ControlFlow) -> Value {
    control_flow_json_fit(g, id, cf, None)
}

/// `cfg` JSON under a token `budget` (`None`: whole). A diagram that does not
/// fit keeps its first boxes and the edges between them, and says so: it
/// carries `truncated: true` and `nodes_more: N`, so a reader never mistakes a
/// cut diagram for a whole one (same marker as the builder's 200-box cap).
pub fn control_flow_json_fit(
    g: &CodeGraph,
    id: NodeId,
    cf: &ControlFlow,
    budget: Option<usize>,
) -> Value {
    let view = control_flow_view(g, id, cf);
    crate::fit_json(budget, |keep| cut_view(&view, keep))
}

/// `view` as schema-1 JSON with at most `keep` boxes.
fn cut_view(view: &ControlFlowView, keep: usize) -> Value {
    if keep >= view.nodes.len() {
        return with_schema(serde_json::to_value(view).unwrap_or(Value::Null));
    }
    let mut cut = view.clone();
    cut.nodes.truncate(keep);
    let kept: Vec<u32> = cut.nodes.iter().map(|n| n.id).collect();
    cut.edges
        .retain(|e| kept.contains(&e.from) && kept.contains(&e.to));
    cut.truncated = true;
    let mut v = with_schema(serde_json::to_value(&cut).unwrap_or(Value::Null));
    if let Some(o) = v.as_object_mut() {
        o.insert("nodes_more".into(), (view.nodes.len() - keep).into());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{CfgNode, Edge, EdgeKind, Node, NodeFlags, NodeStats, SourceSpan};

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
        boxed_as(CfgNodeKind::Block, id, start, end)
    }

    fn boxed_as(kind: CfgNodeKind, id: u32, start: u32, end: u32) -> CfgNode {
        CfgNode {
            id,
            kind,
            label: String::new(),
            start_line: start,
            end_line: end,
            calls: vec![],
        }
    }

    #[test]
    fn a_diagram_over_budget_keeps_its_first_boxes_and_says_how_many_are_missing() {
        let mut g = CodeGraph::new();
        let f = def(&mut g, "crate::f", 1);
        let cf = ControlFlow {
            function: "f".into(),
            start_line: 1,
            end_line: 90,
            nodes: (0..80).map(|i| boxed(i, 2 + i, 2 + i)).collect(),
            edges: (0..79)
                .map(|i| lcw_core::CfgEdge {
                    from: i,
                    to: i + 1,
                    kind: lcw_core::CfgEdgeKind::Next,
                    label: None,
                })
                .collect(),
            truncated: false,
        };
        let whole = control_flow_json_fit(&g, f, &cf, None);
        assert_eq!(whole["nodes"].as_array().unwrap().len(), 80);
        assert!(whole.get("nodes_more").is_none() && whole.get("truncated").is_none());

        let cut = control_flow_json_fit(&g, f, &cf, Some(300));
        let kept = cut["nodes"].as_array().unwrap().len();
        assert!(kept < 80, "{kept}");
        assert_eq!(cut["truncated"], true);
        assert_eq!(cut["nodes_more"], 80 - kept);
        // No edge points at a box that was cut.
        assert!(cut["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["to"].as_u64().unwrap() < kept as u64));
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
        assert_eq!(v["nodes"][3]["lines"], serde_json::json!([6, 8]));
        assert!(v["nodes"][0].get("callees").is_none(), "{v}");
        assert!(v.get("truncated").is_none());
    }

    #[test]
    fn a_one_line_function_links_its_calls_to_the_body_box_only() {
        let mut g = CodeGraph::new();
        let f = def(&mut g, "crate::f", 1);
        let load = def(&mut g, "crate::load", 20);
        let file = g.node(f).span.file();
        g.add_edge(
            f,
            load,
            Edge::new(EdgeKind::DirectCall, SourceSpan::new(file, 1, 9, 1, 15)),
        );
        let cf = ControlFlow {
            function: "f".into(),
            start_line: 1,
            end_line: 1,
            nodes: vec![
                boxed_as(CfgNodeKind::Entry, 0, 1, 1),
                boxed_as(CfgNodeKind::Exit, 1, 1, 1),
                boxed(2, 1, 1),
            ],
            edges: vec![],
            truncated: false,
        };
        assert_eq!(callees_by_box(&g, f, &cf), vec![vec![], vec![], vec![load]]);
    }
}
