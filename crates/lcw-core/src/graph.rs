//! The call graph: the central artifact produced by Layer 1 (parsing) and
//! consumed by Layers 2 (lenses) and 3 (suggestions), plus the renderer.
//!
//! Backed by a `petgraph` [`DiGraph`] for cheap traversal / graph algorithms,
//! but exposed through a small, closed API (Principle I: strict modularity).
//! Callers never touch `petgraph` types directly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;
use petgraph::Direction::{Incoming, Outgoing};
use serde::{Deserialize, Serialize};

use crate::fragment::ReExport;
use crate::ids::{FileId, NodeId};

/// What kind of symbol a node represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// A free function (`fn foo()`).
    Function,
    /// A method or associated function defined in an `impl` block.
    Method,
    /// A closure or async block that we chose to track as its own node.
    Closure,
    /// A call target we could not resolve to a definition (heuristic mode),
    /// e.g. `std`/external crate items or dynamic dispatch.
    External,
}

/// The relationship a directed edge encodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// `foo()` — free/associated function call resolved by path.
    DirectCall,
    /// `x.foo()` — method call (receiver-based).
    MethodCall,
    /// `Type::foo()` — associated call by type path.
    AssociatedCall,
    /// `foo!(...)` — macro invocation.
    MacroCall,
    /// A call resolved through a trait object / generic bound (semantic mode).
    TraitDispatch,
    /// Edge to an [`NodeKind::External`] / unresolved target.
    Unresolved,
    /// The source starts the target on another thread or task —
    /// `thread::spawn(worker)`, `tokio::spawn(async { .. })`, `go f()` — and
    /// carries on concurrently. Kept distinct from a call because it is where
    /// a new thread of control begins: the explorer roots a tree at every
    /// spawn target, and a flow that crosses one crosses into another thread.
    Spawn,
}

impl EdgeKind {
    /// Small stable discriminant used for edge de-duplication keys.
    fn tag(self) -> u8 {
        match self {
            EdgeKind::DirectCall => 0,
            EdgeKind::MethodCall => 1,
            EdgeKind::AssociatedCall => 2,
            EdgeKind::MacroCall => 3,
            EdgeKind::TraitDispatch => 4,
            EdgeKind::Unresolved => 5,
            EdgeKind::Spawn => 6,
        }
    }
}

/// A source location (1-based lines, 0-based columns), byte-free so it is
/// cheap to copy and serialize.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSpan {
    pub file: u32,
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

impl SourceSpan {
    pub fn new(file: FileId, start_line: u32, start_col: u32, end_line: u32, end_col: u32) -> Self {
        Self {
            file: file.0,
            start_line,
            start_col,
            end_line,
            end_col,
        }
    }

    pub fn file(&self) -> FileId {
        FileId(self.file)
    }
}

/// Boolean attributes of a node, packed together to stay cache friendly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeFlags {
    pub is_pub: bool,
    pub is_async: bool,
    pub is_unsafe: bool,
    pub is_test: bool,
    pub is_method: bool,
    pub is_generic: bool,
    /// Exported across a **foreign ABI**: `#[no_mangle]` / `#[export_name]`,
    /// or an explicit `extern "C"`-style ABI on a definition with a body.
    ///
    /// Such a symbol exists precisely so that something *outside* the analyzed
    /// code can call it — a bootloader, a hardware trap vector, a WASM host, a
    /// C caller, a callback registered with a foreign runtime. A call graph
    /// built from this source can never show that caller, so an exported
    /// symbol with no in-graph callers is an entry point, not dead code.
    pub is_exported: bool,
    /// A method in an `impl Trait for Type` block. When the only definition
    /// of a method name is such an impl, the trait is another crate's
    /// (`IntoResponse`, `Display`), so a call by that name on an unknown
    /// receiver is no evidence for this impl.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_trait_impl: bool,
    /// Declared in a `trait` block: the method every call through a trait
    /// object or bound binds to, linked to its implementations by
    /// `TraitDispatch` edges (ADR 0004).
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_trait: bool,
    /// Defined in example or benchmark code (`examples/`, `benches/`), which
    /// `--exclude-examples` drops alongside tests.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_example: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Raw structural counts captured while parsing a function body. These are the
/// *inputs* Layer 2 turns into named [`crate::metric::Metric`]s; keeping them
/// on the node avoids a second pass over the source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStats {
    pub lines_of_code: u32,
    /// Number of decision points (`if`, `match` arm, `while`, `for`, `&&`,
    /// `||`, `?`) used to derive cyclomatic complexity as `decision_points + 1`.
    pub decision_points: u32,
    pub parameters: u32,
    pub statements: u32,
    pub max_nesting: u32,
    pub returns: u32,
    pub unsafe_blocks: u32,
    /// Heuristic count of heap allocations (`Box::new`, `Vec::new`, `vec!`,
    /// `.to_owned()`, `.clone()` on owned types, ...).
    pub allocations: u32,
    pub awaits: u32,
}

/// A node in the call graph: a callable symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    /// Short name, e.g. `parse`.
    pub name: String,
    /// Fully qualified path, e.g. `lcw_core::graph::CodeGraph::parse`.
    pub qualified_name: String,
    /// Owning module path, e.g. `lcw_core::graph`.
    pub module_path: String,
    pub kind: NodeKind,
    pub span: SourceSpan,
    pub flags: NodeFlags,
    pub stats: NodeStats,
}

impl Node {
    /// Convenience constructor for an unresolved / external call target.
    pub fn external(qualified_name: impl Into<String>) -> Self {
        let qualified_name = qualified_name.into();
        let name = qualified_name
            .rsplit("::")
            .next()
            .unwrap_or(&qualified_name)
            .to_string();
        Node {
            id: NodeId(u32::MAX),
            name,
            qualified_name,
            module_path: String::new(),
            kind: NodeKind::External,
            span: SourceSpan::default(),
            flags: NodeFlags::default(),
            stats: NodeStats::default(),
        }
    }

    /// Cyclomatic complexity derived from captured decision points.
    pub fn cyclomatic_complexity(&self) -> u32 {
        self.stats.decision_points + 1
    }
}

/// A directed call edge with a call site and a multiplicity `count`
/// (repeated identical calls are merged and counted). `call_site` is the
/// first recorded site; the sites of the calls merged into it after that are
/// kept in `extra_sites`, in the order they were added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub kind: EdgeKind,
    pub call_site: SourceSpan,
    pub count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_sites: Vec<SourceSpan>,
    /// The first of the merged call sites that sits inside a loop body or a
    /// per-element iterator closure (`for`, `while`, `loop`, `.map(|x| ..)`
    /// on an iterator): the call runs once per iteration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_site: Option<SourceSpan>,
    /// Every merged call site sits inside a closure handed to a
    /// blocking-allowed context (`block_in_place`), so blocking there does
    /// not stall an async executor.
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocking_ok: bool,
    /// Every merged call site is `.await`ed directly (`f(x).await`): the
    /// callee is async, whatever its name suggests (`tokio::fs::File::create`
    /// imported as `File`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub awaited: bool,
}

impl Edge {
    pub fn new(kind: EdgeKind, call_site: SourceSpan) -> Self {
        Edge {
            kind,
            call_site,
            count: 1,
            extra_sites: Vec::new(),
            loop_site: None,
            blocking_ok: false,
            awaited: false,
        }
    }

    /// This edge with its call-site context: whether the call runs per loop
    /// iteration, and whether blocking is allowed there.
    pub fn with_context(mut self, in_loop: bool, blocking_ok: bool) -> Self {
        if in_loop {
            self.loop_site = Some(self.call_site);
        }
        self.blocking_ok = blocking_ok;
        self
    }

    /// This edge with its call `.await`ed directly.
    pub fn with_awaited(mut self, awaited: bool) -> Self {
        self.awaited = awaited;
        self
    }

    /// Every recorded call site: `call_site`, then `extra_sites`.
    pub fn sites(&self) -> impl Iterator<Item = SourceSpan> + '_ {
        std::iter::once(self.call_site).chain(self.extra_sites.iter().copied())
    }
}

/// The call graph plus its interned file table.
#[derive(Debug, Clone, Default)]
pub struct CodeGraph {
    graph: DiGraph<Node, Edge>,
    files: Vec<PathBuf>,
    file_index: HashMap<PathBuf, FileId>,
    qualified_index: HashMap<String, NodeId>,
    edge_index: HashMap<(u32, u32, u8), petgraph::graph::EdgeIndex>,
    /// `pub use` items, a side table beside the call graph: they are not
    /// callable, so they are not nodes (ADR 0001).
    exports: Vec<ReExport>,
}

#[inline]
fn to_idx(id: NodeId) -> NodeIndex {
    NodeIndex::new(id.index())
}

#[inline]
fn to_id(idx: NodeIndex) -> NodeId {
    NodeId(idx.index() as u32)
}

impl CodeGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a graph pre-sized for roughly `nodes` nodes and `edges` edges.
    /// Reserving up front avoids the repeated reallocations (and memory churn)
    /// of growing the node/edge storage and lookup tables one entry at a time,
    /// which matters when rebuilding large graphs (e.g. [`from_snapshot`]).
    ///
    /// [`from_snapshot`]: CodeGraph::from_snapshot
    pub fn with_capacity(nodes: usize, edges: usize) -> Self {
        CodeGraph {
            graph: DiGraph::with_capacity(nodes, edges),
            files: Vec::new(),
            file_index: HashMap::new(),
            qualified_index: HashMap::with_capacity(nodes),
            edge_index: HashMap::with_capacity(edges),
            exports: Vec::new(),
        }
    }

    /// Record a `pub use` item. `export.span.file` must be an interned file id.
    pub fn add_export(&mut self, export: ReExport) {
        self.exports.push(export);
    }

    /// Every recorded `pub use` item, in insertion order.
    pub fn exports(&self) -> &[ReExport] {
        &self.exports
    }

    /// Approximate resident size of the graph in bytes: the node/edge structs
    /// plus the heap behind node name strings, the interned file table, and the
    /// lookup indices (whose keys duplicate the qualified names). Intended for
    /// perf tracking / telemetry on large repos, not exact accounting.
    pub fn estimated_bytes(&self) -> usize {
        let node_structs = self.graph.node_count() * std::mem::size_of::<Node>();
        let node_strings: usize = self
            .graph
            .node_weights()
            .map(|n| n.name.capacity() + n.qualified_name.capacity() + n.module_path.capacity())
            .sum();
        // petgraph stores each edge with its two endpoints; approximate that.
        let edge_structs = self.graph.edge_count()
            * (std::mem::size_of::<Edge>() + 2 * std::mem::size_of::<u32>());
        let files = self.files.capacity() * std::mem::size_of::<PathBuf>()
            + self
                .files
                .iter()
                .map(|p| p.as_os_str().len())
                .sum::<usize>();
        // The qualified-name index keeps a second copy of each name as its key.
        let qualified_index: usize = self
            .qualified_index
            .keys()
            .map(|k| k.capacity() + std::mem::size_of::<NodeId>())
            .sum();
        let edge_index = self.edge_index.len()
            * (std::mem::size_of::<(u32, u32, u8)>()
                + std::mem::size_of::<petgraph::graph::EdgeIndex>());
        let file_index: usize = self
            .file_index
            .keys()
            .map(|p| p.as_os_str().len() + std::mem::size_of::<FileId>())
            .sum();
        node_structs
            + node_strings
            + edge_structs
            + files
            + qualified_index
            + edge_index
            + file_index
    }

    // -- files ------------------------------------------------------------

    /// Intern a file path, returning a stable [`FileId`].
    pub fn intern_file(&mut self, path: impl Into<PathBuf>) -> FileId {
        let path = path.into();
        if let Some(&id) = self.file_index.get(&path) {
            return id;
        }
        let id = FileId(self.files.len() as u32);
        self.files.push(path.clone());
        self.file_index.insert(path, id);
        id
    }

    pub fn file_path(&self, id: FileId) -> Option<&Path> {
        self.files.get(id.index()).map(|p| p.as_path())
    }

    pub fn files(&self) -> impl Iterator<Item = (FileId, &Path)> {
        self.files
            .iter()
            .enumerate()
            .map(|(i, p)| (FileId(i as u32), p.as_path()))
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    // -- nodes ------------------------------------------------------------

    /// Insert a node, assigning and returning its [`NodeId`]. If a node with
    /// the same non-empty `qualified_name` already exists it is returned
    /// as-is (interning), which is how call targets get linked to defs.
    pub fn add_node(&mut self, mut node: Node) -> NodeId {
        if !node.qualified_name.is_empty() {
            if let Some(&existing) = self.qualified_index.get(&node.qualified_name) {
                // Upgrade a previously-external placeholder to a real def.
                if self.graph[to_idx(existing)].kind == NodeKind::External
                    && node.kind != NodeKind::External
                {
                    node.id = existing;
                    self.graph[to_idx(existing)] = node;
                }
                return existing;
            }
        }
        let idx = self.graph.add_node(node);
        let id = to_id(idx);
        self.graph[idx].id = id;
        let qn = self.graph[idx].qualified_name.clone();
        if !qn.is_empty() {
            self.qualified_index.insert(qn, id);
        }
        id
    }

    /// Look up an existing node by fully qualified name.
    pub fn node_by_qualified(&self, qualified_name: &str) -> Option<NodeId> {
        self.qualified_index.get(qualified_name).copied()
    }

    /// Get-or-create a node for a fully qualified name, creating an external
    /// placeholder via `make` when absent.
    pub fn intern_node(&mut self, qualified_name: &str, make: impl FnOnce() -> Node) -> NodeId {
        if let Some(&id) = self.qualified_index.get(qualified_name) {
            return id;
        }
        self.add_node(make())
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.graph[to_idx(id)]
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.graph[to_idx(id)]
    }

    pub fn try_node(&self, id: NodeId) -> Option<&Node> {
        self.graph.node_weight(to_idx(id))
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.graph.node_weights()
    }

    pub fn node_ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.graph.node_indices().map(to_id)
    }

    pub fn node_count(&self) -> usize {
        self.graph.node_count()
    }

    // -- edges ------------------------------------------------------------

    /// Add a call edge, merging with an identical existing edge (same
    /// endpoints and kind) by incrementing its `count` and keeping the new
    /// edge's call sites in `extra_sites`.
    pub fn add_edge(&mut self, from: NodeId, to: NodeId, edge: Edge) {
        let key = (from.0, to.0, edge.kind.tag());
        if let Some(&eidx) = self.edge_index.get(&key) {
            if let Some(w) = self.graph.edge_weight_mut(eidx) {
                w.count = w.count.saturating_add(edge.count);
                w.extra_sites.push(edge.call_site);
                w.extra_sites.extend(edge.extra_sites);
                w.loop_site = w.loop_site.or(edge.loop_site);
                w.blocking_ok &= edge.blocking_ok;
                w.awaited &= edge.awaited;
                return;
            }
        }
        let eidx = self.graph.add_edge(to_idx(from), to_idx(to), edge);
        self.edge_index.insert(key, eidx);
    }

    pub fn edge_count(&self) -> usize {
        self.graph.edge_count()
    }

    /// Iterate `(from, to, &edge)` over all edges.
    pub fn edges(&self) -> impl Iterator<Item = (NodeId, NodeId, &Edge)> {
        self.graph
            .edge_references()
            .map(|e| (to_id(e.source()), to_id(e.target()), e.weight()))
    }

    pub fn neighbors_out(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.graph
            .neighbors_directed(to_idx(id), Outgoing)
            .map(to_id)
    }

    pub fn neighbors_in(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.graph
            .neighbors_directed(to_idx(id), Incoming)
            .map(to_id)
    }

    /// Outgoing edges of `id` as `(callee, &edge)`, so callers can see the
    /// edge kind, multiplicity and call site — not just the neighbor.
    pub fn edges_out(&self, id: NodeId) -> impl Iterator<Item = (NodeId, &Edge)> + '_ {
        self.graph
            .edges_directed(to_idx(id), Outgoing)
            .map(|e| (to_id(e.target()), e.weight()))
    }

    /// Incoming edges of `id` as `(caller, &edge)`.
    pub fn edges_in(&self, id: NodeId) -> impl Iterator<Item = (NodeId, &Edge)> + '_ {
        self.graph
            .edges_directed(to_idx(id), Incoming)
            .map(|e| (to_id(e.source()), e.weight()))
    }

    pub fn out_degree(&self, id: NodeId) -> usize {
        self.graph.neighbors_directed(to_idx(id), Outgoing).count()
    }

    pub fn in_degree(&self, id: NodeId) -> usize {
        self.graph.neighbors_directed(to_idx(id), Incoming).count()
    }

    /// Access the underlying `petgraph` graph for algorithms that live in
    /// other crates (e.g. SCC detection in `lcw-analysis`). This is the one
    /// deliberate seam in the closed API.
    pub fn raw(&self) -> &DiGraph<Node, Edge> {
        &self.graph
    }

    // -- export -----------------------------------------------------------

    /// Produce a flat, serialization-friendly view (nodes + edges arrays).
    pub fn export(&self) -> GraphExport<'_> {
        let edges = self
            .edges()
            .map(|(from, to, e)| EdgeExport::new(from, to, e))
            .collect();
        GraphExport {
            files: self.files.iter().map(|p| p.as_path()).collect(),
            nodes: self.graph.node_weights().collect(),
            edges,
        }
    }

    /// Produce an **owned**, round-trippable snapshot. Unlike [`export`], this
    /// deserializes back into a `CodeGraph` (via [`from_snapshot`]), which is
    /// how the engine ships a graph across the Tauri/webview boundary to the
    /// wasm renderer.
    ///
    /// [`export`]: CodeGraph::export
    /// [`from_snapshot`]: CodeGraph::from_snapshot
    pub fn snapshot(&self) -> GraphSnapshot {
        GraphSnapshot {
            files: self.files.clone(),
            nodes: self.graph.node_weights().cloned().collect(),
            edges: self
                .edges()
                .map(|(from, to, e)| EdgeExport::new(from, to, e))
                .collect(),
            exports: self.exports.clone(),
        }
    }

    /// Rebuild a graph from a [`GraphSnapshot`], preserving node indices (so
    /// edge endpoints, layout positions and pick ids all stay aligned).
    ///
    /// Nodes are inserted in order — `petgraph` hands back sequential indices —
    /// so `nodes[i]` keeps index `i`; the qualified-name and edge lookup tables
    /// are rebuilt to match.
    pub fn from_snapshot(snapshot: GraphSnapshot) -> Self {
        let mut g = CodeGraph::with_capacity(snapshot.nodes.len(), snapshot.edges.len());
        g.exports = snapshot.exports;
        g.files.reserve(snapshot.files.len());
        g.file_index.reserve(snapshot.files.len());
        for (i, path) in snapshot.files.into_iter().enumerate() {
            let id = FileId(i as u32);
            g.files.push(path.clone());
            g.file_index.insert(path, id);
        }
        for node in snapshot.nodes {
            let idx = g.graph.add_node(node);
            let id = to_id(idx);
            g.graph[idx].id = id;
            let qn = g.graph[idx].qualified_name.clone();
            if !qn.is_empty() {
                g.qualified_index.insert(qn, id);
            }
        }
        let n = g.graph.node_count() as u32;
        for e in snapshot.edges {
            if e.from.0 < n && e.to.0 < n {
                let key = (e.from.0, e.to.0, e.kind.tag());
                let eidx = g.graph.add_edge(
                    to_idx(e.from),
                    to_idx(e.to),
                    Edge {
                        kind: e.kind,
                        call_site: e.call_site,
                        count: e.count,
                        extra_sites: e.extra_sites,
                        loop_site: e.loop_site,
                        blocking_ok: e.blocking_ok,
                        awaited: e.awaited,
                    },
                );
                g.edge_index.insert(key, eidx);
            }
        }
        g
    }
}

/// Owned/borrowed flat view of a [`CodeGraph`] for JSON export and tests.
#[derive(Debug, Serialize)]
pub struct GraphExport<'a> {
    pub files: Vec<&'a Path>,
    pub nodes: Vec<&'a Node>,
    pub edges: Vec<EdgeExport>,
}

/// An owned, round-trippable snapshot of a [`CodeGraph`] (see
/// [`CodeGraph::snapshot`] / [`CodeGraph::from_snapshot`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphSnapshot {
    pub files: Vec<PathBuf>,
    pub nodes: Vec<Node>,
    pub edges: Vec<EdgeExport>,
    /// Absent in snapshots written before re-exports were recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<ReExport>,
}

/// An edge flattened with explicit endpoints (edges alone don't store them).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeExport {
    pub from: NodeId,
    pub to: NodeId,
    pub kind: EdgeKind,
    pub call_site: SourceSpan,
    pub count: u32,
    /// Absent in snapshots written before multi-site edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_sites: Vec<SourceSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_site: Option<SourceSpan>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocking_ok: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub awaited: bool,
}

impl EdgeExport {
    fn new(from: NodeId, to: NodeId, e: &Edge) -> Self {
        EdgeExport {
            from,
            to,
            kind: e.kind,
            call_site: e.call_site,
            count: e.count,
            extra_sites: e.extra_sites.clone(),
            loop_site: e.loop_site,
            blocking_ok: e.blocking_ok,
            awaited: e.awaited,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def_node(qn: &str) -> Node {
        Node {
            id: NodeId(0),
            name: qn.rsplit("::").next().unwrap_or(qn).to_string(),
            qualified_name: qn.to_string(),
            module_path: qn
                .rsplit_once("::")
                .map(|(m, _)| m.to_string())
                .unwrap_or_default(),
            kind: NodeKind::Function,
            span: SourceSpan::default(),
            flags: NodeFlags::default(),
            stats: NodeStats::default(),
        }
    }

    #[test]
    fn with_capacity_behaves_like_new() {
        let mut g = CodeGraph::with_capacity(8, 8);
        let f = g.intern_file("src/lib.rs");
        let a = g.add_node(def_node("m::a"));
        let b = g.add_node(def_node("m::b"));
        g.add_edge(
            a,
            b,
            Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, 1, 0, 1, 1)),
        );
        assert_eq!(g.node_count(), 2);
        assert_eq!(g.edge_count(), 1);
        assert_eq!(g.node_by_qualified("m::a"), Some(a));
    }

    #[test]
    fn estimated_bytes_grows_with_content() {
        let empty = CodeGraph::new().estimated_bytes();
        let mut g = CodeGraph::new();
        for i in 0..50 {
            g.add_node(def_node(&format!("mymod::func_number_{i}")));
        }
        assert!(
            g.estimated_bytes() > empty,
            "a populated graph should estimate larger than an empty one"
        );
    }

    #[test]
    fn edges_in_and_out_expose_edge_weights() {
        let mut g = CodeGraph::new();
        let f = g.intern_file("src/lib.rs");
        let a = g.add_node(def_node("m::a"));
        let b = g.add_node(def_node("m::b"));
        g.add_edge(
            a,
            b,
            Edge::new(EdgeKind::MethodCall, SourceSpan::new(f, 7, 0, 7, 9)),
        );
        g.add_edge(
            a,
            b,
            Edge::new(EdgeKind::MethodCall, SourceSpan::new(f, 9, 0, 9, 9)),
        );
        let out: Vec<_> = g.edges_out(a).collect();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, b);
        assert_eq!(out[0].1.kind, EdgeKind::MethodCall);
        assert_eq!(out[0].1.count, 2);
        assert_eq!(out[0].1.call_site.start_line, 7);
        let lines: Vec<u32> = out[0].1.sites().map(|s| s.start_line).collect();
        assert_eq!(lines, vec![7, 9]);
        let inc: Vec<_> = g.edges_in(b).collect();
        assert_eq!(inc.len(), 1);
        assert_eq!(inc[0].0, a);
        assert!(g.edges_in(a).next().is_none());
    }

    #[test]
    fn snapshot_roundtrip_preserves_counts_and_lookup() {
        let mut g = CodeGraph::new();
        let f = g.intern_file("src/lib.rs");
        let a = g.add_node(def_node("m::a"));
        let b = g.add_node(def_node("m::b"));
        g.add_edge(
            a,
            b,
            Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, 1, 0, 1, 1)),
        );
        g.add_edge(
            a,
            b,
            Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, 4, 0, 4, 1)),
        );
        let g2 = CodeGraph::from_snapshot(g.snapshot());
        assert_eq!(g2.node_count(), 2);
        assert_eq!(g2.edge_count(), 1);
        assert_eq!(g2.node_by_qualified("m::b"), Some(b));
        let (_, e) = g2.edges_out(a).next().unwrap();
        assert_eq!(e.count, 2);
        assert_eq!(e.extra_sites, vec![SourceSpan::new(f, 4, 0, 4, 1)]);
    }

    #[test]
    fn snapshots_without_extra_sites_still_load() {
        let json = r#"{"files":["src/lib.rs"],"nodes":[],"edges":[{"from":0,"to":0,"kind":"direct_call","call_site":{"file":0,"start_line":3,"start_col":0,"end_line":3,"end_col":1},"count":2}]}"#;
        let snap: GraphSnapshot = serde_json::from_str(json).unwrap();
        assert!(snap.edges[0].extra_sites.is_empty());
        let out = serde_json::to_string(&snap).unwrap();
        assert!(!out.contains("extra_sites"));
    }
}
