//! The Leptos shell: a toolbar (repo path + analyze), an **Explorer** sidebar
//! (entry points + the crate ▸ module ▸ type ▸ function outline), the wgpu
//! graph canvas, and a detail pane that answers "what comes in / what goes
//! out" for the selected node, traces a flow between two nodes and expands
//! the call tree below the selection.
//!
//! Reactive UI state lives in Leptos signals; the GPU viewer and the graph it
//! renders live in a plain `Rc<RefCell<_>>` (wgpu handles are `!Send` and don't
//! belong in the reactive graph). Every navigation question is answered by
//! `lcw-query` — the same code the CLI and the native viewer run — so this
//! file is wiring and rendering only (Principle I).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use lcw_core::{CfgEdgeKind, CfgNodeKind, ControlFlowView};
use lcw_core::{
    CodeGraph, Diagnostic, EdgeKind, GroupBox, NodeId, NodeKind, SourceSnippet, Suggestion, Summary,
};
use lcw_desktop_api::ControlFlowArgs;
use lcw_query::{
    branches, call_tree, connection, edge_kind_str, entry_points, file_module, focus_target,
    kind_str, node_card, node_named, outline, primary_entry, public_api, reach_count, run_roots,
    ApiKind, CallRef, CallTreeNode, CallTreeOptions, Connection, Direction, EntryKind, NodeCard,
    Outline, OutlineNode, PublicApi, RootKind,
};
use lcw_render::cfg_layout::{layout_cfg, CfgLayout, BOX_H, BOX_W};
use lcw_render::interact;
use lcw_render::web::WebViewer;
use lcw_render::{
    apply_filter, build_scene_with, compute_matches, draw_groups, filter_is_active, group_color,
    group_labels, highlight, select_labels, BundleOptions, FilterStyle, Incident, LabelOptions,
    MinimapView, SceneData, SceneOptions,
};
use leptos::html::Canvas;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, MouseEvent, WheelEvent};

use crate::flow_diagram::{self, CallTreeLayout, FlowTreeNode};
use crate::loading::{phase_label, LoadState, Running, StepState};
use crate::transport::{self, EngineTransport, ExplainContext, ExplainMetrics, FocusRequest, Host};

/// Bounded call tree shown under the selected node.
const TREE_DEPTH: u32 = 3;
const TREE_WIDTH: usize = 8;
/// Zoom (px per world unit) guaranteed when the camera jumps to a node. Enough
/// to tell neighbors apart, low enough to keep the surrounding structure in
/// frame: jumping straight to maximum magnification loses the context that
/// makes the jump useful.
const FOCUS_ZOOM: f32 = 1.5;
/// Rows shown per entry-point kind before "… n more".
const ENTRIES_PER_KIND: usize = 12;
/// Callers/callees listed in the detail pane before "… n more".
const CALLS_SHOWN: usize = 30;
/// Canvas click resolved to a node or a crate box background.
enum PickResult {
    Node(usize),
    Group(usize),
}

/// Inset (px) used when fitting the graph into the minimap.
const MINIMAP_PADDING: f32 = 8.0;

/// A single projected node label for the DOM overlay.
#[derive(Clone, Debug, PartialEq)]
struct LabelBox {
    text: String,
    /// Canvas-pixel position of the node center.
    x: f64,
    y: f64,
    /// Font size in px, scaled with the node's on-screen size.
    font: f64,
    /// For a crate name rather than a node: the box's CSS color and the
    /// width the name may take before it is clipped. `x`/`y` are then the
    /// name's top-left corner.
    group: Option<(String, f64)>,
}

/// Non-reactive render state (GPU viewer + data needed for interaction).
#[derive(Default)]
struct RenderState {
    canvas: Option<HtmlCanvasElement>,
    minimap: Option<HtmlCanvasElement>,
    viewer: Option<WebViewer>,
    /// The scene currently on screen (after bundling + filter + highlight).
    scene: Option<SceneData>,
    graph: Option<CodeGraph>,
    /// Raw per-node positions from the transport, kept so the display scene can
    /// be rebuilt when bundling/filter/selection change.
    positions: Vec<[f32; 2]>,
    /// One box per crate from the transport; empty when the layout is not
    /// grouped (an older `fixture.json`).
    groups: Vec<GroupBox>,
    /// Whether the crate boxes are drawn (the toolbar's "crates" toggle).
    boxes_on: bool,
    /// `(short_name, qualified_name)` per node index, for labels + search.
    names: Vec<(String, String)>,
    /// Current toolbar state mirrored here so the pure rebuild is signal-free.
    query: String,
    bundle: bool,
    labels_on: bool,
    /// Navigation state mirrored for the pure scene rebuild (see `Nav`).
    selected: Option<usize>,
    anchor: Option<usize>,
    path: Vec<usize>,
    /// Which of the selection's edges light up (the toolbar's in/out toggle).
    incident: Incident,
    /// Where the current press landed: what a click picks, and what the drag
    /// threshold is measured from.
    press: Option<(f64, f64)>,
    /// Last cursor position while a drag is in progress.
    drag: Option<(f64, f64)>,
    /// Whether the press has travelled past the click slop, making it a pan.
    /// Until then the camera stays put and a release is a click.
    moved: bool,
    /// Whether a minimap drag (recenter) is in progress.
    mm_drag: bool,
}

impl RenderState {
    /// Build the display scene from the raw graph + positions, applying the
    /// current bundling, search-filter and selection/flow highlighting. All
    /// the heavy lifting lives in `lcw-render` pure functions (unit-tested
    /// there).
    fn compose_scene(&self) -> Option<SceneData> {
        let graph = self.graph.as_ref()?;
        let opts = SceneOptions {
            bundle: self.bundle.then(BundleOptions::default),
        };
        let mut scene = build_scene_with(graph, &self.positions, &opts);
        if self.boxes_on {
            // Names go in the DOM overlay (crisp at any zoom), not the scene.
            draw_groups(&mut scene, &self.groups, false);
        }
        if filter_is_active(&self.query) {
            let matched = compute_matches(
                &self.query,
                self.names.iter().map(|(n, q)| (n.as_str(), q.as_str())),
            );
            scene = apply_filter(&scene, &matched, FilterStyle::default());
        }
        if self.selected.is_some() || !self.path.is_empty() {
            let (nodes, edges) = highlight(
                &scene,
                self.selected,
                self.anchor,
                &self.path,
                self.incident,
            );
            scene.nodes = nodes;
            scene.edges = edges;
        }
        Some(scene)
    }
}

type Shared = Rc<RefCell<RenderState>>;

// ---------------------------------------------------------------------------
// Explorer data (computed once per analysis from `lcw-query`)
// ---------------------------------------------------------------------------

/// One row of the flattened outline tree (pre-order).
#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: usize,
    depth: u32,
    label: String,
    is_scope: bool,
    /// Graph node index, for functions.
    node: Option<usize>,
    functions: u32,
    entries: u32,
    entry: Option<EntryKind>,
    cyclomatic: u32,
    /// Index of the parent row in the flat list.
    parent: Option<usize>,
}

/// One entry point for the "start here" list.
#[derive(Clone, Debug, PartialEq)]
struct EntryRow {
    node: usize,
    name: String,
    kind: EntryKind,
    location: String,
    /// Functions reachable from a `main` (computed for mains only).
    reach: Option<usize>,
}

/// Where a thread of control begins (see [`lcw_query::run_roots`]).
#[derive(Clone, Debug, PartialEq)]
struct RootRow {
    node: usize,
    name: String,
    kind: RootKind,
    /// The single best place to start reading.
    primary: bool,
    location: String,
    reach: usize,
    /// Short names of the functions that spawn it (spawned roots only).
    spawned_by: Vec<String>,
    test_only: bool,
}

/// One visible row of the run tree. Rows are identified by their *path* from
/// the root, not their node: the same function can hang under several
/// parents, and opening it under one must not open it under all of them.
#[derive(Clone, Debug, PartialEq)]
struct RunRow {
    path: Vec<usize>,
    node: usize,
    depth: usize,
    name: String,
    /// Tooltip: where it is and how it is reached.
    detail: String,
    /// `(css class, text)` for the badge a root carries.
    badge: Option<(&'static str, &'static str)>,
    /// Reached by a spawn rather than a call: a new thread starts here.
    spawned: bool,
    recursive: bool,
    expandable: bool,
    open: bool,
}

/// Cap on rendered run-tree rows. Opening everything in a large program can
/// produce thousands; past this the tree says so rather than freezing the page.
const RUN_ROWS_MAX: usize = 600;

/// Everything the Explorer sidebar needs.
#[derive(Clone, Debug, PartialEq, Default)]
struct ExplorerData {
    outline: Outline,
    rows: Vec<Row>,
    entries: Vec<EntryRow>,
    roots: Vec<RootRow>,
}

fn short_location(graph: &CodeGraph, id: NodeId) -> String {
    let n = graph.node(id);
    match graph.file_path(n.span.file()) {
        Some(p) if n.kind != NodeKind::External => {
            let base = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("{base}:{}", n.span.start_line)
        }
        _ => "external".to_string(),
    }
}

fn flatten_into(n: &OutlineNode, parent: Option<usize>, rows: &mut Vec<Row>) {
    let idx = rows.len();
    rows.push(Row {
        id: n.id,
        depth: n.depth,
        label: n.label.clone(),
        is_scope: n.is_scope(),
        node: n.node.map(|id| id.0 as usize),
        functions: n.functions,
        entries: n.entries,
        entry: n.entry,
        cyclomatic: n.cyclomatic,
        parent,
    });
    for c in &n.children {
        flatten_into(c, Some(idx), rows);
    }
}

/// Rows whose every ancestor is expanded.
fn visible_rows(rows: &[Row], expanded: &HashSet<usize>) -> Vec<Row> {
    let mut vis = vec![false; rows.len()];
    let mut out = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let v = match r.parent {
            None => true,
            Some(p) => vis[p] && expanded.contains(&rows[p].id),
        };
        vis[i] = v;
        if v {
            out.push(r.clone());
        }
    }
    out
}

/// A path shortened to its last two components (`src-tauri/build.rs:1`), which
/// keeps the directory that disambiguates a file without the absolute prefix.
/// The full path stays available as a tooltip.
fn compact_location(location: &str) -> String {
    let (path, line) = match location.rsplit_once(':') {
        Some((p, l)) if l.chars().all(|c| c.is_ascii_digit()) && !l.is_empty() => (p, Some(l)),
        _ => (location, None),
    };
    let mut parts: Vec<&str> = path.rsplit(['/', '\\']).take(2).collect();
    parts.reverse();
    let short = parts.join("/");
    match line {
        Some(l) => format!("{short}:{l}"),
        None => short,
    }
}

fn build_explorer(graph: &CodeGraph) -> ExplorerData {
    let outline = outline(graph);
    let mut rows = Vec::with_capacity(outline.functions + outline.scopes);
    for root in &outline.roots {
        flatten_into(root, None, &mut rows);
    }
    let mut entries: Vec<EntryRow> = entry_points(graph)
        .into_iter()
        .map(|e| EntryRow {
            node: e.id.0 as usize,
            name: graph.node(e.id).qualified_name.clone(),
            kind: e.kind,
            location: short_location(graph, e.id),
            // Program entries and foreign-ABI exports always get their reach:
            // on a bare-metal or WASM codebase those *are* the starting points.
            reach: matches!(e.kind, EntryKind::Main | EntryKind::Exported)
                .then(|| reach_count(graph, e.id, Direction::Callees)),
        })
        .collect();
    // Rank the `main`s by how much code they drive, so the program's real
    // entry comes first and the "Main" button lands there. A repo usually has
    // several: a build script, a two-line wasm bootstrap, the actual binary.
    // Alphabetical order would offer `build::main` (reach 0) first.
    entries.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| b.reach.cmp(&a.reach))
            .then_with(|| a.name.cmp(&b.name))
    });
    let primary = primary_entry(graph);
    let roots = run_roots(graph)
        .into_iter()
        .map(|r| RootRow {
            node: r.node.0 as usize,
            name: graph.node(r.node).qualified_name.clone(),
            kind: r.kind,
            primary: Some(r.node) == primary,
            location: short_location(graph, r.node),
            reach: r.reach,
            spawned_by: r
                .spawned_by
                .iter()
                .map(|&s| graph.node(s).name.clone())
                .collect(),
            test_only: r.test_only,
        })
        .collect();
    ExplorerData {
        outline,
        rows,
        entries,
        roots,
    }
}

/// The run tree's open rows. A row is named by its path: its root's index,
/// then the index of each branch taken below it. Paths, not node ids, because
/// one function can sit under several parents and open under only some.
type OpenPaths = HashSet<Vec<usize>>;

/// The run tree's visible rows: every root, and below each open path the
/// branches `lcw_query::branches` reports for it — so opening a row costs one
/// query for that row, and nothing is computed for closed subtrees.
fn run_rows(graph: &CodeGraph, roots: &[RootRow], open: &OpenPaths) -> Vec<RunRow> {
    let mut out = Vec::new();
    for r in roots {
        let path = vec![r.node];
        let is_open = open.contains(&path);
        let how = match r.kind {
            RootKind::Program => "program entry".to_string(),
            RootKind::Exported => "exported: entered from outside this code".to_string(),
            RootKind::Spawned => format!("spawned by {}", r.spawned_by.join(", ")),
        };
        let badge = match (r.kind, r.primary, r.test_only) {
            (_, true, _) => ("main", "start"),
            (RootKind::Program, ..) => ("main", "main"),
            (RootKind::Exported, ..) => ("export", "export"),
            (RootKind::Spawned, _, true) => ("test", "test thread"),
            (RootKind::Spawned, ..) => ("thread", "thread"),
        };
        out.push(RunRow {
            path: path.clone(),
            node: r.node,
            depth: 0,
            name: r.name.clone(),
            detail: format!("{how} · reaches {} fn · {}", r.reach, r.location),
            badge: Some(badge),
            spawned: r.kind == RootKind::Spawned,
            recursive: false,
            expandable: r.reach > 0,
            open: is_open,
        });
        if is_open {
            grow_run_rows(graph, &path, open, &mut out);
        }
        if out.len() >= RUN_ROWS_MAX {
            break;
        }
    }
    out
}

fn grow_run_rows(graph: &CodeGraph, path: &[usize], open: &OpenPaths, out: &mut Vec<RunRow>) {
    let ids: Vec<NodeId> = path.iter().map(|&i| NodeId(i as u32)).collect();
    let Some(&here) = ids.last() else { return };
    for b in branches(graph, here, &ids, false) {
        if out.len() >= RUN_ROWS_MAX {
            return;
        }
        let idx = b.node.0 as usize;
        let mut child = path.to_vec();
        child.push(idx);
        let expandable = b.has_branches && !b.recursive;
        let is_open = expandable && open.contains(&child);
        let node = graph.node(b.node);
        let times = if b.count > 1 {
            format!(" ×{}", b.count)
        } else {
            String::new()
        };
        let how = if b.via == EdgeKind::Spawn {
            "spawned (runs on another thread)"
        } else {
            edge_kind_str(b.via)
        };
        out.push(RunRow {
            path: child.clone(),
            node: idx,
            depth: path.len(),
            name: node.name.clone(),
            detail: format!(
                "{how}{times} · L{} · {}",
                b.line,
                short_location(graph, b.node)
            ),
            badge: None,
            spawned: b.via == EdgeKind::Spawn,
            recursive: b.recursive,
            expandable,
            open: is_open,
        });
        if is_open {
            grow_run_rows(graph, &child, open, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Navigation state (selection, flow, call tree, history)
// ---------------------------------------------------------------------------

/// One hop of a traced flow.
#[derive(Clone, Debug, PartialEq)]
struct Hop {
    node: usize,
    name: String,
}

/// A display-ready call tree (names resolved, so the view needs no graph).
#[derive(Clone, Debug, PartialEq)]
struct TreeItem {
    node: usize,
    name: String,
    location: String,
    external: bool,
    repeat: bool,
    truncated: usize,
    children: Vec<TreeItem>,
}

fn tree_item(graph: &CodeGraph, n: &CallTreeNode) -> TreeItem {
    let node = graph.node(n.id);
    TreeItem {
        node: n.id.0 as usize,
        name: node.name.clone(),
        location: short_location(graph, n.id),
        external: node.kind == NodeKind::External,
        repeat: n.repeat,
        truncated: n.truncated,
        children: n.children.iter().map(|c| tree_item(graph, c)).collect(),
    }
}

fn tree_to_flow(item: &TreeItem) -> FlowTreeNode {
    FlowTreeNode {
        graph_index: item.node,
        name: item.name.clone(),
        repeat: item.repeat,
        external: item.external,
        children: item.children.iter().map(tree_to_flow).collect(),
    }
}

/// Source code shown in the detail pane's Code tab.
#[derive(Clone, Debug, PartialEq)]
enum SourcePane {
    Idle,
    Loading,
    Ready(SourceSnippet),
    Error(String),
    External,
}

/// LLM explanation shown below the source snippet.
#[derive(Clone, Debug, PartialEq)]
enum ExplanationPane {
    Idle,
    Loading,
    Ready(String),
    Error(String),
}

/// Which backend powers the Explain button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExplainProvider {
    Ollama,
    Gemini,
    Copy,
}

impl ExplainProvider {
    fn api_name(self) -> Option<&'static str> {
        match self {
            ExplainProvider::Ollama => Some("ollama"),
            ExplainProvider::Gemini => Some("gemini"),
            ExplainProvider::Copy => None,
        }
    }
}

/// Detail pane tab: metrics/flow vs source code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailTab {
    Details,
    Flow,
    Code,
}

/// Reactive navigation state. All `Copy` signals, so it can be handed to
/// every component and closure freely.
#[derive(Clone, Copy)]
struct Nav {
    selected: RwSignal<Option<usize>>,
    card: RwSignal<Option<NodeCard>>,
    /// Flow source ("trace from here").
    anchor: RwSignal<Option<usize>>,
    anchor_name: RwSignal<String>,
    /// Traced path between anchor and selection, in call order (empty when
    /// none); `flow` says which way it runs, or why there is none.
    chain: RwSignal<Vec<Hop>>,
    flow: RwSignal<FlowKind>,
    tree: RwSignal<Option<TreeItem>>,
    /// Previously selected nodes, for "back".
    history: RwSignal<Vec<usize>>,
    /// Source snippet for the Code tab.
    source: RwSignal<SourcePane>,
    /// Analyzed repository root (for resolving relative file paths).
    repo_root: RwSignal<String>,
    /// Last successful analyze used graph.sqlite (diagnostics may be incomplete).
    analysis_from_cache: RwSignal<bool>,
    /// LLM explanation below the source snippet.
    explanation: RwSignal<ExplanationPane>,
    explain_provider: RwSignal<ExplainProvider>,
    detail_tab: RwSignal<DetailTab>,
    /// The editor's cursor line in the selected node's file (VS Code sync),
    /// marked in the Code tab and kept in its snippet.
    cursor: RwSignal<Option<u32>>,
    /// The Code tab's file changed since the analyze (VS Code live source).
    source_changed: RwSignal<bool>,
    /// Which Explorer view is showing; focus switches it to the API view.
    explorer_tab: RwSignal<ExplorerTab>,
    /// The public API shown in the Explorer's API view (a function-less
    /// crate root the editor focused), if any.
    api: RwSignal<Option<ApiView>>,
    /// The control-flow diagram overlay (ADR 0002).
    cfg: RwSignal<CfgPane>,
    /// Diagrams left by following a call inside the overlay, newest last:
    /// "← back" reopens them.
    cfg_back: RwSignal<Vec<CfgTarget>>,
    /// The language the graph was analyzed in (`None`: semantic / config).
    language: RwSignal<Option<String>>,
}

impl Nav {
    fn new() -> Self {
        Nav {
            selected: RwSignal::new(None),
            card: RwSignal::new(None),
            anchor: RwSignal::new(None),
            anchor_name: RwSignal::new(String::new()),
            chain: RwSignal::new(Vec::new()),
            flow: RwSignal::new(FlowKind::Idle),
            tree: RwSignal::new(None),
            history: RwSignal::new(Vec::new()),
            source: RwSignal::new(SourcePane::Idle),
            repo_root: RwSignal::new(String::new()),
            analysis_from_cache: RwSignal::new(false),
            explanation: RwSignal::new(ExplanationPane::Idle),
            explain_provider: RwSignal::new(ExplainProvider::Ollama),
            detail_tab: RwSignal::new(DetailTab::Details),
            cursor: RwSignal::new(None),
            source_changed: RwSignal::new(false),
            explorer_tab: RwSignal::new(ExplorerTab::Run),
            api: RwSignal::new(None),
            cfg: RwSignal::new(CfgPane::Closed),
            cfg_back: RwSignal::new(Vec::new()),
            language: RwSignal::new(None),
        }
    }

    fn reset(&self) {
        self.selected.set(None);
        self.card.set(None);
        self.anchor.set(None);
        self.anchor_name.set(String::new());
        self.chain.set(Vec::new());
        self.flow.set(FlowKind::Idle);
        self.tree.set(None);
        self.history.set(Vec::new());
        self.source.set(SourcePane::Idle);
        self.repo_root.set(String::new());
        self.analysis_from_cache.set(false);
        self.explanation.set(ExplanationPane::Idle);
        self.detail_tab.set(DetailTab::Details);
        self.cursor.set(None);
        self.source_changed.set(false);
        self.api.set(None);
        self.cfg.set(CfgPane::Closed);
        self.cfg_back.set(Vec::new());
    }
}

/// The control-flow overlay's state.
#[derive(Clone, Debug, PartialEq)]
enum CfgPane {
    Closed,
    /// Waiting for the diagram of this function.
    Loading(String),
    Ready(Box<CfgShown>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
struct CfgShown {
    view: ControlFlowView,
    layout: CfgLayout,
    /// The function's file (as the graph names it), for jumps to a box's lines.
    file: String,
    /// The box whose calls are listed under the diagram.
    selected: Option<u32>,
}

/// A function whose diagram the overlay can show.
#[derive(Clone, Debug, PartialEq)]
struct CfgTarget {
    /// Qualified name, as the graph and `lcw cfg` know it.
    name: String,
    /// Its file, as the graph names it.
    file: String,
}

/// Ask the host for the control-flow diagram of the function on `card` and
/// show it in the overlay (ADR 0002), starting a fresh "← back" trail.
fn open_cfg(nav: Nav, card: &NodeCard) {
    nav.cfg_back.set(Vec::new());
    show_cfg(
        nav,
        CfgTarget {
            name: card.qualified_name.clone(),
            file: card.file.clone(),
        },
    );
}

/// Load `target`'s diagram into the overlay; the back trail is the caller's.
fn show_cfg(nav: Nav, target: CfgTarget) {
    let CfgTarget { name, file } = target;
    nav.cfg.set(CfgPane::Loading(name.clone()));
    let args = ControlFlowArgs {
        path: nav.repo_root.get_untracked(),
        symbol: name.clone(),
        language: nav.language.get_untracked(),
    };
    spawn_local(async move {
        let result = transport::active().control_flow(args).await;
        // A newer request (or Close) wins over a late answer.
        if nav
            .cfg
            .with_untracked(|c| *c != CfgPane::Loading(name.clone()))
        {
            return;
        }
        nav.cfg.set(match result {
            Ok(view) => {
                let layout = layout_cfg(&view);
                CfgPane::Ready(Box::new(CfgShown {
                    view,
                    layout,
                    file,
                    selected: None,
                }))
            }
            Err(e) => CfgPane::Failed(e),
        });
    });
}

/// A module's public API as the Explorer lists it (see [`public_api`]).
#[derive(Clone, Debug, PartialEq)]
struct ApiView {
    module: String,
    rows: Vec<ApiRow>,
}

#[derive(Clone, Debug, PartialEq)]
struct ApiRow {
    name: String,
    kind: ApiKind,
    path: String,
    functions: usize,
    /// The function to select: the item itself, or a type's / module's first.
    node: Option<usize>,
    /// `file:line` of the `pub use` that exposes it.
    via: Option<String>,
}

impl ApiView {
    fn new(graph: &CodeGraph, api: PublicApi) -> Self {
        let rows = api
            .items
            .into_iter()
            .map(|i| ApiRow {
                via: i.via.and_then(|s| {
                    graph
                        .file_path(s.file())
                        .map(|p| format!("{}:{}", lcw_core::display_path(p), s.start_line))
                }),
                name: i.name,
                kind: i.kind,
                path: i.path,
                functions: i.functions,
                node: i.node.map(|n| n.0 as usize),
            })
            .collect();
        ApiView {
            module: api.module,
            rows,
        }
    }
}

/// How the flow source and the selection connect — the shape of
/// [`lcw_query::Connection`] without its path, which lives in `Nav::chain`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlowKind {
    /// No source set, or the source itself is selected.
    Idle,
    /// The source calls its way to the selection.
    Downstream,
    /// The selection calls its way to the source.
    Upstream,
    /// No call path either way.
    Unconnected,
}

/// The actions components can trigger. `Rc` closures because they capture the
/// (`!Send`) render state.
#[derive(Clone)]
struct Actions {
    /// Select node `idx`; `true` also moves the camera onto it.
    go: Rc<dyn Fn(usize, bool)>,
    /// Mark the selection as the flow source.
    trace: Rc<dyn Fn()>,
    clear_flow: Rc<dyn Fn()>,
    back: Rc<dyn Fn()>,
    /// Center the camera on the selection.
    locate: Rc<dyn Fn()>,
    clear: Rc<dyn Fn()>,
    /// The run tree's visible rows for the given roots and open paths. An
    /// action because it needs the graph, which lives in the render state.
    run_rows: RunRowsFn,
}

/// See [`Actions::run_rows`].
type RunRowsFn = Rc<dyn Fn(&[RootRow], &OpenPaths) -> Vec<RunRow>>;

/// A `Copy + Send` handle to the actions. Leptos requires reactive closures
/// (`{move || ...}` blocks) to be `Send`, and `Actions` is not, so views hold
/// this thread-local-storage handle and fetch the closures when they run.
type ActionsHandle = StoredValue<Actions, LocalStorage>;
type StateHandle = StoredValue<Shared, LocalStorage>;

/// Inclusive end line for source snippets when the graph span is missing or partial.
fn node_snippet_end(card: &NodeCard) -> u32 {
    if card.end_line >= card.line && card.end_line > 0 {
        card.end_line
    } else if card.metrics.lines_of_code > 0 {
        card.line
            .saturating_add(card.metrics.lines_of_code)
            .saturating_sub(1)
    } else {
        card.line
    }
}

/// Fetch source for the Code tab. Ignores stale responses when the user has
/// already moved to another node. The snippet also covers `nav.cursor` (an
/// editor cursor just outside the node's span); in VS Code it is the live
/// document, with the span relocated to where the definition is now.
fn load_node_source(nav: Nav, idx: usize, card: &NodeCard, whole_file: bool) {
    if card.file.is_empty() {
        nav.source.set(SourcePane::External);
        return;
    }
    nav.source.set(SourcePane::Loading);
    nav.explanation.set(ExplanationPane::Idle);
    nav.source_changed.set(false);
    let file = card.file.clone();
    let (start, end) = (card.line, node_snippet_end(card));
    let qualified_name = card.qualified_name.clone();
    let cursor = nav.cursor.get_untracked();
    let repo_root = nav.repo_root.get_untracked();
    spawn_local(async move {
        let result = transport::read_source_snippet(
            file,
            start,
            end,
            repo_root,
            whole_file,
            qualified_name,
            cursor,
        )
        .await;
        if nav.selected.get_untracked() != Some(idx) {
            return;
        }
        let ready = result.is_ok();
        nav.source.set(match result {
            Ok((snip, changed)) => {
                nav.source_changed.set(changed);
                SourcePane::Ready(snip)
            }
            Err(e) => SourcePane::Error(e),
        });
        if ready && !whole_file {
            scroll_code_to_highlight();
        }
    });
}

/// Select a node: query its card, call tree and (if an anchor is set) the
/// flow path, then recolor the scene and optionally move the camera.
fn select_node(
    state: &Shared,
    nav: Nav,
    labels: RwSignal<Vec<LabelBox>>,
    idx: usize,
    center: bool,
    push_history: bool,
) {
    // 1. Query the graph under a short borrow.
    let (card, tree, chain, flow, pos) = {
        let s = state.borrow();
        let Some(graph) = s.graph.as_ref() else {
            return;
        };
        let id = NodeId(idx as u32);
        let Some(card) = node_card(graph, id) else {
            return;
        };
        let opts = CallTreeOptions {
            max_depth: TREE_DEPTH,
            max_children: TREE_WIDTH,
            ..Default::default()
        };
        let tree = tree_item(graph, &call_tree(graph, id, &opts));
        // Both directions, and "no path" as its own answer: see
        // `lcw_query::connection` for why a one-way search looked broken.
        let (chain, flow) = match nav.anchor.get_untracked() {
            Some(a) if a != idx => {
                let c = connection(graph, NodeId(a as u32), id, interact::FLOW_MAX_DEPTH);
                let kind = match &c {
                    Connection::Downstream(_) => FlowKind::Downstream,
                    Connection::Upstream(_) => FlowKind::Upstream,
                    Connection::Unconnected => FlowKind::Unconnected,
                    Connection::Same => FlowKind::Idle,
                };
                let hops = c
                    .path()
                    .iter()
                    .map(|&h| Hop {
                        node: h.0 as usize,
                        name: graph.node(h).name.clone(),
                    })
                    .collect();
                (hops, kind)
            }
            _ => (Vec::new(), FlowKind::Idle),
        };
        (card, tree, chain, flow, s.positions.get(idx).copied())
    };

    // 2. History + reactive state.
    if push_history {
        if let Some(prev) = nav.selected.get_untracked() {
            if prev != idx {
                nav.history.update(|h| {
                    h.push(prev);
                    if h.len() > 64 {
                        h.remove(0);
                    }
                });
            }
        }
    }
    nav.selected.set(Some(idx));
    nav.card.set(Some(card.clone()));
    nav.tree.set(Some(tree));
    nav.chain.set(chain.clone());
    nav.flow.set(flow);
    // In the editor the source is the editor itself (compact layout).
    if !card.file.is_empty() && !compact_layout() {
        nav.detail_tab.set(DetailTab::Code);
    }
    load_node_source(nav, idx, &card, false);
    // The detail pane keeps its scroll position, so after clicking something
    // far down (a callee, a call-tree row) the new node's header would be
    // above the fold. Bring it back into view.
    scroll_side_to_top();

    // 3. Recolor the scene, move the camera if asked.
    {
        let mut s = state.borrow_mut();
        s.selected = Some(idx);
        s.path = chain.iter().map(|h| h.node).collect();
        if center {
            if let (Some(p), Some(viewer)) = (pos, s.viewer.as_mut()) {
                viewer.focus_on(p[0], p[1], FOCUS_ZOOM);
            }
        }
    }
    rebuild_and_refresh(state, labels);
}

/// Select a node the user picked in the panel (canvas, lists, back) and move
/// the editor onto its definition. Editor focus requests go through
/// [`apply_focus`] instead, which never reveals, so the two directions of the
/// sync cannot bounce off each other.
fn pick_node(
    state: &Shared,
    nav: Nav,
    labels: RwSignal<Vec<LabelBox>>,
    idx: usize,
    center: bool,
    push_history: bool,
) {
    nav.cursor.set(None);
    select_node(state, nav, labels, idx, center, push_history);
    if nav.selected.get_untracked() != Some(idx) {
        return;
    }
    if let Some(card) = nav.card.get_untracked() {
        let end = node_snippet_end(&card);
        transport::sync_editor(
            card.file,
            card.line,
            end,
            nav.repo_root.get_untracked(),
            card.qualified_name,
            true,
        );
    }
}

fn clear_selection(state: &Shared, nav: Nav, labels: RwSignal<Vec<LabelBox>>) {
    nav.cursor.set(None);
    nav.selected.set(None);
    nav.card.set(None);
    nav.tree.set(None);
    nav.chain.set(Vec::new());
    nav.flow.set(FlowKind::Idle);
    nav.source.set(SourcePane::Idle);
    nav.explanation.set(ExplanationPane::Idle);
    nav.detail_tab.set(DetailTab::Details);
    {
        let mut s = state.borrow_mut();
        s.selected = None;
        s.path.clear();
    }
    rebuild_and_refresh(state, labels);
}

fn make_actions(state: Shared, nav: Nav, labels: RwSignal<Vec<LabelBox>>) -> Actions {
    let go = {
        let state = state.clone();
        Rc::new(move |idx: usize, center: bool| {
            pick_node(&state, nav, labels, idx, center, true);
        }) as Rc<dyn Fn(usize, bool)>
    };
    let trace = {
        let state = state.clone();
        Rc::new(move || {
            let Some(sel) = nav.selected.get_untracked() else {
                return;
            };
            let name = nav
                .card
                .with_untracked(|c| c.as_ref().map(|c| c.name.clone()))
                .unwrap_or_default();
            nav.anchor.set(Some(sel));
            nav.anchor_name.set(name);
            nav.chain.set(Vec::new());
            nav.flow.set(FlowKind::Idle);
            {
                let mut s = state.borrow_mut();
                s.anchor = Some(sel);
                s.path.clear();
            }
            rebuild_and_refresh(&state, labels);
        }) as Rc<dyn Fn()>
    };
    let clear_flow = {
        let state = state.clone();
        Rc::new(move || {
            nav.anchor.set(None);
            nav.anchor_name.set(String::new());
            nav.chain.set(Vec::new());
            nav.flow.set(FlowKind::Idle);
            {
                let mut s = state.borrow_mut();
                s.anchor = None;
                s.path.clear();
            }
            rebuild_and_refresh(&state, labels);
        }) as Rc<dyn Fn()>
    };
    let back = {
        let state = state.clone();
        Rc::new(move || {
            let prev = nav.history.try_update(|h| h.pop()).flatten();
            if let Some(idx) = prev {
                pick_node(&state, nav, labels, idx, true, false);
            }
        }) as Rc<dyn Fn()>
    };
    let locate = {
        let state = state.clone();
        Rc::new(move || {
            let Some(sel) = nav.selected.get_untracked() else {
                return;
            };
            {
                let mut s = state.borrow_mut();
                let pos = s.positions.get(sel).copied();
                if let (Some(p), Some(viewer)) = (pos, s.viewer.as_mut()) {
                    viewer.focus_on(p[0], p[1], FOCUS_ZOOM);
                }
            }
            refresh_view(&state, labels);
        }) as Rc<dyn Fn()>
    };
    let clear = {
        let state = state.clone();
        Rc::new(move || clear_selection(&state, nav, labels)) as Rc<dyn Fn()>
    };
    let run_rows = {
        let state = state.clone();
        Rc::new(move |roots: &[RootRow], open: &OpenPaths| {
            let s = state.borrow();
            match s.graph.as_ref() {
                Some(graph) => run_rows(graph, roots, open),
                None => Vec::new(),
            }
        }) as RunRowsFn
    };
    Actions {
        go,
        trace,
        clear_flow,
        back,
        locate,
        clear,
        run_rows,
    }
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

#[component]
pub fn App() -> impl IntoView {
    let state: Shared = Rc::new(RefCell::new(RenderState {
        labels_on: true,
        boxes_on: true,
        ..RenderState::default()
    }));

    // VS Code opens on the project the user right-clicked, in the language
    // the extension picked, from the saved graph only when it is fresh.
    let initial_repo = transport::initial_repo_path();
    let use_cache = RwSignal::new(transport::initial_use_cache());
    let path = RwSignal::new(initial_repo.unwrap_or_default());
    let semantic = RwSignal::new(false);
    let language_choices = RwSignal::new(Vec::<(String, String)>::new());
    let selected_language =
        RwSignal::new(transport::initial_language().unwrap_or_else(|| "rust".into()));
    let busy = RwSignal::new(false);
    let load = RwSignal::new(LoadState::Idle);
    // An editor focus request that arrived before the graph it targets.
    let pending_focus: PendingFocus = Rc::new(RefCell::new(transport::initial_focus()));
    let status = RwSignal::new(String::from("Idle — enter a repository path and analyze."));
    let error = RwSignal::new(Option::<String>::None);
    let summary = RwSignal::new(Option::<Summary>::None);
    let vertical = RwSignal::new(String::new());
    let suggestions = RwSignal::new(Vec::<Suggestion>::new());
    let diagnostics = RwSignal::new(Vec::<Diagnostic>::new());
    let diag_lens = RwSignal::new(Option::<String>::None);

    // Explorer + navigation state.
    let explorer = RwSignal::new(ExplorerData::default());
    let expanded = RwSignal::new(HashSet::<usize>::new());
    // Open paths of the run tree (see `RunRow`).
    let run_open = RwSignal::new(HashSet::<Vec<usize>>::new());
    let tree_query = RwSignal::new(String::new());
    let nav = Nav::new();

    // Toolbar state for the render/UX features.
    let query = RwSignal::new(String::new());
    let show_labels = RwSignal::new(true);
    let bundle = RwSignal::new(false);
    let show_boxes = RwSignal::new(true);
    // Projected labels for the DOM overlay; updated on every camera change.
    let labels = RwSignal::new(Vec::<LabelBox>::new());

    let actions: ActionsHandle = StoredValue::new_local(make_actions(state.clone(), nav, labels));
    let state_handle: StateHandle = StoredValue::new_local(state.clone());

    // Stream backend progress into the status line and the loading overlay.
    transport::on_progress(move |p| {
        status.set(format!("[{}] {}", p.phase, p.message));
        load.update(|l| {
            if let LoadState::Running(r) = l {
                r.advance(&p.phase, &p.message);
            }
        });
    });

    // The editor asks to show a function: select it now, or once the graph
    // being loaded is ready.
    {
        let state = state.clone();
        let pending = pending_focus.clone();
        transport::on_focus(move |req| {
            if busy.get_untracked() || state.borrow().graph.is_none() {
                *pending.borrow_mut() = Some(req);
            } else {
                apply_focus(&state, nav, labels, status, &req);
            }
        });
    }

    let refresh_languages: Rc<dyn Fn()> = Rc::new({
        move || {
            if !transport::has_engine() {
                language_choices.set(vec![("rust".into(), "Rust".into())]);
                selected_language.set("rust".into());
                return;
            }
            let repo = path.get_untracked();
            if repo.trim().is_empty() {
                language_choices.set(Vec::new());
                return;
            }
            spawn_local(async move {
                match transport::discover_repo_languages(repo).await {
                    Ok(choices) => {
                        let pairs: Vec<(String, String)> =
                            choices.into_iter().map(|c| (c.id, c.label)).collect();
                        if pairs.is_empty() {
                            language_choices.set(vec![("rust".into(), "Rust".into())]);
                            selected_language.set("rust".into());
                        } else {
                            let cur = selected_language.get_untracked();
                            if !pairs.iter().any(|(id, _)| id == &cur) {
                                selected_language.set(pairs[0].0.clone());
                            }
                            language_choices.set(pairs);
                        }
                    }
                    Err(_) => {
                        language_choices.set(vec![("rust".into(), "Rust".into())]);
                    }
                }
            });
        }
    });

    let refresh_languages_on_input = {
        let refresh = refresh_languages.clone();
        move |ev: web_sys::Event| {
            path.set(target_value(&ev));
            refresh();
        }
    };

    let refresh_languages_on_load = refresh_languages.clone();

    let canvas_ref = NodeRef::<Canvas>::new();
    let minimap_ref = NodeRef::<Canvas>::new();

    // The minimap canvas: remember it and wire click/drag-to-recenter.
    {
        let state = state.clone();
        minimap_ref.on_load(move |canvas: HtmlCanvasElement| {
            state.borrow_mut().minimap = Some(canvas.clone());
            wire_minimap(&canvas, state.clone(), labels);
            redraw_minimap(&state);
        });
    }

    // The analysis itself, shared by the Analyze button and the automatic load
    // in browser dev mode. Reads its inputs untracked: it runs from an event
    // handler or a mount hook, never as part of a reactive computation.
    let run_analysis: Rc<dyn Fn()> = {
        let state = state.clone();
        let pending_focus = pending_focus.clone();
        Rc::new(move || {
            let pending_focus = pending_focus.clone();
            let repo = path.get_untracked();
            let hosted = transport::has_engine();
            if hosted && repo.trim().is_empty() {
                error.set(Some("Please enter a repository path.".into()));
                return;
            }
            let state = state.clone();
            let sem = semantic.get_untracked();
            let cache = use_cache.get_untracked();
            let lang = if sem {
                None
            } else {
                Some(selected_language.get_untracked())
            };
            if !hosted {
                if cache {
                    error.set(Some(
                        "Cached load requires the Tauri desktop app (browser dev mode uses fixture.json)."
                            .into(),
                    ));
                    return;
                }
                if sem {
                    error.set(Some(
                        "Semantic analysis requires the Tauri desktop app (rust-analyzer cannot \
                         run in the browser). Run `cargo tauri dev -- --features semantic` from \
                         apps/desktop/src-tauri, or pre-bake a fixture with \
                         `lcw-dev ui --semantic <repo>`."
                            .into(),
                    ));
                    return;
                }
                if transport::looks_like_filesystem_path(&repo) {
                    error.set(Some(format!(
                        "Browser dev mode cannot analyze a repository path ({repo}). \
                             Leave the path empty to reload fixture.json, or run \
                             `lcw-dev ui <repo>` to refresh the fixture."
                    )));
                    return;
                }
            }
            busy.set(true);
            error.set(None);
            load.set(LoadState::Running(Running::start(cache)));
            nav.reset();
            nav.language.set(lang.clone());
            status.set(
                if hosted {
                    if cache {
                        "Loading cached graph…"
                    } else {
                        "Starting analysis…"
                    }
                } else {
                    "Browser dev mode: loading fixture…"
                }
                .into(),
            );
            spawn_local(async move {
                // Tauri or the VS Code extension hosts the engine; a plain
                // browser gets a fixture (see `transport::FixtureTransport`).
                // Same trait, same UI code.
                let result = transport::active().analyze(repo, sem, cache, lang).await;
                match result {
                    Ok(view) => {
                        let report = view.report;
                        nav.repo_root.set(view.repo_root.clone());
                        nav.analysis_from_cache.set(cache);
                        summary.set(Some(report.summary));
                        vertical.set(report.vertical.to_string());
                        suggestions.set(report.suggestions.clone());
                        diagnostics.set(report.diagnostics.clone());
                        let graph = CodeGraph::from_snapshot(report.graph);
                        let names: Vec<(String, String)> = graph
                            .nodes()
                            .map(|n| (n.name.clone(), n.qualified_name.clone()))
                            .collect();
                        let ex = build_explorer(&graph);
                        // Crates start open so the top-level modules show.
                        let open: HashSet<usize> = ex
                            .rows
                            .iter()
                            .filter(|r| r.is_scope && r.depth == 0)
                            .map(|r| r.id)
                            .collect();
                        expanded.set(open);
                        // Open the primary root one level: the tree should
                        // answer "what does the program do first" on sight.
                        run_open.set(
                            ex.roots
                                .iter()
                                .filter(|r| r.primary)
                                .map(|r| vec![r.node])
                                .collect(),
                        );
                        explorer.set(ex);
                        let scene = {
                            let mut s = state.borrow_mut();
                            s.graph = Some(graph);
                            s.positions = view.positions.clone();
                            s.groups = view.groups.clone();
                            s.names = names;
                            s.selected = None;
                            s.anchor = None;
                            s.path.clear();
                            s.compose_scene()
                        };
                        state.borrow_mut().scene = scene;
                        match present_scene(&state).await {
                            Err(e) => {
                                load.set(LoadState::Failed(e.clone()));
                                error.set(Some(e));
                            }
                            Ok(swapped) => {
                                // The renderer fell back to a replacement canvas
                                // (see `present_scene`): its listeners went with
                                // the old node, so wire the new one.
                                if let Some(fresh) = swapped {
                                    wire_pointer_events(&fresh, state.clone(), nav, labels);
                                }
                                refresh_view(&state, labels);
                                load.set(LoadState::Idle);
                                status.set(
                                    "Analysis complete — walk the Run tree from main and its threads."
                                        .into(),
                                );
                                let focus = pending_focus.borrow_mut().take();
                                if let Some(req) = focus {
                                    apply_focus(&state, nav, labels, status, &req);
                                }
                            }
                        }
                    }
                    Err(e) if e == transport::CANCELLED => {
                        status.set("Cancelled.".into());
                        load.set(LoadState::Cancelled);
                    }
                    Err(e) => {
                        status.set(e.clone());
                        load.set(LoadState::Failed(if cache {
                            format!(
                                "{e}\n\nTip: uncheck \"cached\" for a fresh parse, or run \
                                 `lcw analyze` on this repo first so graph.sqlite exists."
                            )
                        } else {
                            e
                        }));
                    }
                }
                busy.set(false);
            });
        })
    };
    let on_analyze = {
        let run = run_analysis.clone();
        move |_| run()
    };
    let on_retry = {
        let run = run_analysis.clone();
        move |_| run()
    };
    let on_browse = move |_| {
        let current = path.get_untracked();
        let refresh = refresh_languages.clone();
        spawn_local(async move {
            match transport::pick_repo_folder(&current).await {
                Ok(Some(p)) => {
                    path.set(p);
                    error.set(None);
                    refresh();
                }
                Ok(None) => {}
                Err(e) => error.set(Some(e)),
            }
        });
    };

    // Once the canvas is connected to the DOM, remember it and wire
    // interaction. In browser dev mode, also load the analysis: `lcw-dev ui`
    // serves exactly one, the fixture it wrote beside the page, so there is
    // nothing to ask — and waiting for someone to type its name hid the whole
    // Explorer behind an empty screen. It starts here rather than in a
    // separate effect because presenting a scene needs the canvas this hook
    // has just recorded; anywhere else could race it. VS Code loads the
    // workspace folder the same way. Tauri has no such default: there the
    // user picks the repository.
    {
        let state = state.clone();
        let run = run_analysis.clone();
        canvas_ref.on_load(move |canvas: HtmlCanvasElement| {
            resize_canvas(&canvas);
            state.borrow_mut().canvas = Some(canvas.clone());
            wire_pointer_events(&canvas, state.clone(), nav, labels);
            wire_resize(state.clone(), labels);
            match transport::host() {
                Host::Browser => run(),
                Host::VsCode if !path.get_untracked().trim().is_empty() => {
                    refresh_languages_on_load();
                    run();
                }
                _ => {}
            }
        });
    }

    let on_fit = {
        let state = state.clone();
        move |_| {
            {
                let mut s = state.borrow_mut();
                if let (Some(scene), Some(viewer)) = (s.scene.clone(), s.viewer.as_mut()) {
                    viewer.fit(scene.min, scene.max);
                }
            }
            refresh_view(&state, labels);
        }
    };

    // "Entry": jump to the best starting point — of the program entries and
    // foreign-ABI exports, whichever drives the most code (`reach` is computed
    // for exactly those). On a workspace full of build scripts and dev tools
    // that is the real binary; on a kernel it is the export the bootloader
    // jumps to, which is not a `main` at all.
    let on_main = move |_| {
        let main = explorer.with_untracked(|ex| {
            ex.entries
                .iter()
                .filter(|e| e.reach.is_some())
                .max_by_key(|e| e.reach)
                .or_else(|| ex.entries.first())
                .map(|e| e.node)
        });
        if let Some(idx) = main {
            actions.with_value(|a| (a.go)(idx, true));
        }
    };

    // Search box: recompute matches + re-color the scene without moving the view.
    let on_search = {
        let state = state.clone();
        move |ev: web_sys::Event| {
            let q = target_value(&ev);
            query.set(q.clone());
            state.borrow_mut().query = q;
            rebuild_and_refresh(&state, labels);
        }
    };

    // Toggle curved edge bundling (rebuilds edge geometry, keeps the camera).
    let on_bundle = {
        let state = state.clone();
        move |ev: web_sys::Event| {
            let on = target_checked(&ev);
            bundle.set(on);
            state.borrow_mut().bundle = on;
            rebuild_and_refresh(&state, labels);
        }
    };

    // Which of the selected node's edges light up: callers, callees or both.
    let incident = RwSignal::new(Incident::Both);
    let set_incident = {
        let state = state.clone();
        move |mode: Incident| {
            incident.set(mode);
            state.borrow_mut().incident = mode;
            rebuild_and_refresh(&state, labels);
        }
    };
    let incident_button = move |mode: Incident, text: &'static str, title: &'static str| {
        let set = set_incident.clone();
        let class = match mode {
            Incident::In => "seg in",
            Incident::Out => "seg out",
            Incident::Both => "seg both",
        };
        view! {
            <button
                class=class
                class:active=move || incident.get() == mode
                aria-pressed=move || (incident.get() == mode).to_string()
                title=title
                on:click=move |_| set(mode)
            >
                {text}
            </button>
        }
    };

    // Toggle the crate boxes (rebuilds the scene; positions stay grouped).
    let on_boxes = {
        let state = state.clone();
        move |ev: web_sys::Event| {
            let on = target_checked(&ev);
            show_boxes.set(on);
            state.borrow_mut().boxes_on = on;
            rebuild_and_refresh(&state, labels);
        }
    };

    // Toggle the label overlay (cheap: just recompute the projected set).
    let on_labels = {
        let state = state.clone();
        move |ev: web_sys::Event| {
            let on = target_checked(&ev);
            show_labels.set(on);
            state.borrow_mut().labels_on = on;
            refresh_view(&state, labels);
        }
    };

    let has_graph = move || summary.get().is_some();

    view! {
        <div class="app">
            <header class="toolbar">
                <div class="brand">"Live Code Walk"</div>
                <div class="path-row">
                <input
                    class="path"
                    type="text"
                    placeholder=if transport::has_engine() { "/path/to/repo" } else { "fixture.json (browser dev mode)" }
                    prop:value=move || path.get()
                    on:input=refresh_languages_on_input
                />
                <button
                    type="button"
                    class="browse"
                    on:click=on_browse
                    title=if transport::has_engine() {
                        "Choose repository folder"
                    } else {
                        "Enter repository path or fixture URL (browser dev mode)"
                    }
                >
                    "Browse…"
                </button>
                </div>
                <Show when=move || !language_choices.get().is_empty() && !semantic.get()>
                    <div class="lang-row" title="Analyze one language at a time (separate graphs per language)">
                        <For
                            each=move || language_choices.get()
                            key=|(id, _)| id.clone()
                            children=move |(id, label)| {
                                let chip_id = id.clone();
                                let active_id = chip_id.clone();
                                let click_id = chip_id.clone();
                                view! {
                                    <button
                                        type="button"
                                        class="lang-chip"
                                        class:active=move || selected_language.get() == active_id
                                        disabled=move || busy.get()
                                        on:click=move |_| selected_language.set(click_id.clone())
                                    >
                                        {label}
                                    </button>
                                }
                            }
                        />
                    </div>
                </Show>
                <label
                    class="mode"
                    class:disabled=move || !transport::semantic_available()
                    title=move || {
                        if transport::semantic_available() {
                            "Use the rust-analyzer backend when available"
                        } else {
                            "Semantic analysis requires the Tauri desktop app or the VS Code extension (needs an lcw/desktop build with --features semantic)"
                        }
                    }
                >
                    <input
                        type="checkbox"
                        prop:checked=move || semantic.get()
                        on:change=move |ev| {
                            let on = target_checked(&ev);
                            semantic.set(on);
                            if on {
                                use_cache.set(false);
                            }
                        }
                        disabled=move || !transport::semantic_available() || use_cache.get()
                    />
                    "semantic"
                </label>
                <label
                    class="mode"
                    class:disabled=move || !transport::has_engine()
                    title="Load graph.sqlite from a prior analyze (no parse; may be stale)"
                >
                    <input
                        type="checkbox"
                        prop:checked=move || use_cache.get()
                        on:change=move |ev| {
                            let on = target_checked(&ev);
                            use_cache.set(on);
                            if on {
                                semantic.set(false);
                            }
                        }
                        disabled=move || !transport::has_engine() || semantic.get()
                    />
                    "cached"
                </label>
                <button class="primary" on:click=on_analyze disabled=move || busy.get()>
                    <span class="spin-inline" class:hidden=move || !busy.get()></span>
                    {move || if busy.get() {
                        if use_cache.get() { "Loading…" } else { "Analyzing…" }
                    } else if use_cache.get() {
                        "Open cached"
                    } else {
                        "Analyze"
                    }}
                </button>
                <button on:click=on_main disabled=move || !has_graph() title="Jump to the program entry">"Entry"</button>
                <button on:click=on_fit disabled=move || !has_graph()>"Fit"</button>
                <input
                    class="search"
                    type="search"
                    placeholder="highlight nodes…"
                    prop:value=move || query.get()
                    on:input=on_search
                />
                <label class="mode" title="Show labels for the most important nodes">
                    <input
                        type="checkbox"
                        prop:checked=move || show_labels.get()
                        on:change=on_labels
                    />
                    "labels"
                </label>
                <label class="mode" title="Bundle edges into curved lanes to reduce clutter">
                    <input
                        type="checkbox"
                        prop:checked=move || bundle.get()
                        on:change=on_bundle
                    />
                    "bundle"
                </label>
                <label class="mode" title="Draw a box around each crate's functions">
                    <input
                        type="checkbox"
                        prop:checked=move || show_boxes.get()
                        on:change=on_boxes
                    />
                    "crates"
                </label>
                <div class="segmented" role="group" aria-label="Edges of the selected node">
                    {incident_button(Incident::In, "in", "Light up who calls the selected node")}
                    {incident_button(Incident::Out, "out", "Light up what the selected node calls")}
                    {incident_button(Incident::Both, "both", "Light up callers (green) and callees (red)")}
                </div>
            </header>

            {move || {
                error.get().map(|e| view! {
                    <div class="banner error" role="alert">{e}</div>
                })
            }}

            <div class=if compact_layout() { "body compact" } else { "body" }>
                {if compact_layout() {
                    // The editor is the code browser: the node card docks
                    // under the Explorer and the side column goes away.
                    view! {
                        <div class="left-col">
                            <ExplorerPane
                                explorer=explorer
                                expanded=expanded
                                run_open=run_open
                                tree_query=tree_query
                                nav=nav
                                actions=actions
                            />
                            <div class="hsplit split-dock" role="separator" aria-orientation="horizontal" aria-label="Resize node card"></div>
                            <div class="node-dock">
                                <DetailPane nav=nav actions=actions />
                            </div>
                        </div>
                    }
                    .into_any()
                } else {
                    view! {
                        <ExplorerPane
                            explorer=explorer
                            expanded=expanded
                            run_open=run_open
                            tree_query=tree_query
                            nav=nav
                            actions=actions
                        />
                    }
                    .into_any()
                }}
                <div class="splitter split-explorer" role="separator" aria-label="Resize explorer"></div>
                <div class="stage">
                    <canvas node_ref=canvas_ref class="graph" width="1000" height="700"></canvas>
                    <div class="labels">
                        {move || {
                            labels
                                .get()
                                .into_iter()
                                .map(|l| {
                                    let mut style = format!(
                                        "left:{:.1}px;top:{:.1}px;font-size:{:.0}px;",
                                        l.x,
                                        l.y,
                                        l.font,
                                    );
                                    let class = match &l.group {
                                        Some((color, width)) => {
                                            style.push_str(&format!(
                                                "max-width:{width:.0}px;border-left-color:{color};"
                                            ));
                                            "group-label"
                                        }
                                        None => "node-label",
                                    };
                                    view! { <span class=class style=style>{l.text}</span> }
                                })
                                .collect::<Vec<_>>()
                        }}
                    </div>
                    <canvas
                        node_ref=minimap_ref
                        class="minimap"
                        width="200"
                        height="136"
                        title="Overview — click or drag to recenter"
                    ></canvas>
                    <LoadOverlay load=load repo=path on_retry=on_retry />
                    <CfgOverlay nav=nav state=state_handle actions=actions />
                </div>
                <div class="hsplit split-stage" role="separator" aria-orientation="horizontal" aria-label="Resize graph"></div>
                {(!compact_layout()).then(|| view! {
                    <div class="splitter split-side" role="separator" aria-label="Resize detail panel"></div>
                    <aside class="side">
                        <DetailPane nav=nav actions=actions />
                        <Overview summary=summary vertical=vertical />
                        <Suggestions suggestions=suggestions diagnostics=diagnostics state=state_handle actions=actions />
                        <Diagnostics
                            diagnostics=diagnostics
                            lens_filter=diag_lens
                            actions=actions
                            state=state_handle
                        />
                        <Legend />
                    </aside>
                })}
            </div>

            <footer class="status">
                <span class="spin-inline" class:hidden=move || !busy.get()></span>
                {move || status.get()}
            </footer>
        </div>
    }
}

/// Cut a box's text to what fits its width (monospace).
fn fit_text(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The control-flow diagram of one function (ADR 0002), over the canvas.
/// Clicking a box moves the editor to its lines and lists its calls below;
/// clicking a call opens that function's diagram and definition ("← back"
/// returns). "Graph" selects the shown function in the graph; Esc or ✕
/// closes the overlay.
#[component]
fn CfgOverlay(nav: Nav, state: StateHandle, actions: ActionsHandle) -> impl IntoView {
    let panel = NodeRef::<leptos::html::Div>::new();
    // Focus the overlay when it opens, so Esc closes it.
    Effect::new(move |_| {
        if nav.cfg.with(|c| *c != CfgPane::Closed) {
            if let Some(el) = panel.get() {
                let _ = el.focus();
            }
        }
    });
    let close = move || {
        nav.cfg.set(CfgPane::Closed);
        nav.cfg_back.set(Vec::new());
    };
    let back = move || {
        let prev = nav.cfg_back.try_update(|b| b.pop()).flatten();
        if let Some(prev) = prev {
            show_cfg(nav, prev);
        }
    };
    let back_label = move || {
        nav.cfg_back.with(|b| {
            b.last()
                .map(|t| format!("← {}", short_name(&t.name)))
                .unwrap_or_default()
        })
    };
    // Close the overlay and select the shown function in the graph.
    let to_graph = move || {
        let name = match nav.cfg.get_untracked() {
            CfgPane::Ready(s) => s.view.function,
            CfgPane::Loading(n) => n,
            _ => return,
        };
        let idx = state.with_value(|s| {
            s.borrow()
                .graph
                .as_ref()
                .and_then(|g| g.node_by_qualified(&name))
                .map(|id| id.0 as usize)
        });
        close();
        if let Some(idx) = idx {
            actions.with_value(|a| (a.go)(idx, true));
        }
    };
    let on_key = move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Escape" {
            close();
        }
    };
    let body = move || match nav.cfg.get() {
        CfgPane::Closed => ().into_any(),
        CfgPane::Loading(name) => view! {
            <p class="hint">{format!("Building the control-flow diagram of {name}…")}</p>
        }
        .into_any(),
        CfgPane::Failed(e) => view! { <p class="hint warn">{e}</p> }.into_any(),
        CfgPane::Ready(shown) => cfg_view(nav, state, *shown),
    };
    let title = move || match nav.cfg.get() {
        CfgPane::Ready(s) => {
            let t = if s.view.truncated {
                " (cut at 200 boxes)"
            } else {
                ""
            };
            format!("Flow of {} · {}{t}", s.view.function, s.view.at)
        }
        CfgPane::Loading(n) => format!("Flow of {n}"),
        _ => "Flow".to_string(),
    };
    view! {
        <div
            class="cfg-overlay"
            node_ref=panel
            tabindex="0"
            style:display=move || if nav.cfg.with(|c| *c == CfgPane::Closed) { "none" } else { "flex" }
            on:keydown=on_key
        >
            <div class="cfg-head">
                <button
                    class="small cfg-back"
                    style:display=move || if nav.cfg_back.with(Vec::is_empty) { "none" } else { "inline-block" }
                    on:click=move |_| back()
                    title="Back to the previous diagram"
                >
                    {back_label}
                </button>
                <span class="cfg-title">{title}</span>
                <button class="small" on:click=move |_| to_graph() title="Close and select this function in the graph">"Graph"</button>
                <button class="small" on:click=move |_| close() title="Close (Esc)">"✕"</button>
            </div>
            <div class="cfg-body">{body}</div>
        </div>
    }
}

fn cfg_kind_class(kind: CfgNodeKind) -> &'static str {
    match kind {
        CfgNodeKind::Entry => "cfg-box entry",
        CfgNodeKind::Exit => "cfg-box exit",
        CfgNodeKind::Block => "cfg-box block",
        CfgNodeKind::Branch => "cfg-box branch",
        CfgNodeKind::Loop => "cfg-box loop",
        CfgNodeKind::Return => "cfg-box return",
        CfgNodeKind::Panic => "cfg-box panic",
    }
}

fn cfg_edge_class(kind: CfgEdgeKind, back: bool) -> &'static str {
    match (kind, back) {
        (CfgEdgeKind::True, _) => "cfg-edge true",
        (CfgEdgeKind::False, _) => "cfg-edge false",
        (CfgEdgeKind::Error, _) => "cfg-edge error",
        (CfgEdgeKind::Break, _) => "cfg-edge break",
        (CfgEdgeKind::Continue, _) | (_, true) => "cfg-edge back",
        _ => "cfg-edge",
    }
}

/// The last two segments of a qualified name (`Type::method`).
fn short_name(qn: &str) -> String {
    let mut parts: Vec<&str> = qn.rsplit("::").take(2).collect();
    parts.reverse();
    parts.join("::")
}

/// Follow a call from the diagram of `here` into `callee`: show the
/// callee's diagram (with `here` on the back trail) and its definition in
/// the editor, like a "go to definition".
fn follow_call(nav: Nav, state: StateHandle, here: CfgTarget, callee: &str) {
    let card = state.with_value(|s| {
        let s = s.borrow();
        let g = s.graph.as_ref()?;
        node_card(g, g.node_by_qualified(callee)?)
    });
    let Some(card) = card else {
        return;
    };
    nav.cfg_back.update(|b| b.push(here));
    let root = nav.repo_root.get_untracked();
    let (file, line, end) = (card.file.clone(), card.line, card.end_line);
    let qn = card.qualified_name.clone();
    if transport::can_reveal() {
        spawn_local(async move {
            // Best effort: the diagram still opens when the editor cannot.
            let _ = transport::reveal_in_editor(file, line, end, root, qn).await;
        });
    }
    show_cfg(
        nav,
        CfgTarget {
            name: card.qualified_name,
            file: card.file,
        },
    );
}

/// The diagram itself plus the selected box's calls.
fn cfg_view(nav: Nav, state: StateHandle, shown: CfgShown) -> AnyView {
    let CfgShown {
        view: cf,
        layout,
        file,
        selected,
    } = shown;
    let routes: Vec<AnyView> = layout
        .routes
        .iter()
        .map(|r| {
            let label = r.label.clone().map(|l| {
                view! {
                    <text class="cfg-edge-label" x=r.label_at.0 y=r.label_at.1>{fit_text(&l, 18)}</text>
                }
            });
            view! {
                <path class=cfg_edge_class(r.kind, r.back) d=r.d.clone() fill="none" marker-end="url(#cfg-arrow)" />
                {label}
            }
            .into_any()
        })
        .collect();
    let boxes: Vec<AnyView> = cf
        .nodes
        .iter()
        .filter_map(|n| layout.boxes.get(n.id as usize).map(|p| (n, *p)))
        .map(|(n, p)| {
            let [start, end] = n.lines;
            let main = match n.kind {
                CfgNodeKind::Entry => "start".to_string(),
                CfgNodeKind::Exit => "end".to_string(),
                CfgNodeKind::Return if n.label.is_empty() => "return".to_string(),
                CfgNodeKind::Return => format!("return {}", n.label),
                _ => n.label.clone(),
            };
            let lines = if start == end {
                format!("L{start}")
            } else {
                format!("L{start}-{end}")
            };
            let meta = if n.calls.is_empty() {
                lines
            } else {
                format!("{lines} · {}", n.calls.join(", "))
            };
            let id = n.id;
            let file = file.clone();
            let qn = cf.function.clone();
            let class = if selected == Some(id) {
                format!("{} selected", cfg_kind_class(n.kind))
            } else {
                cfg_kind_class(n.kind).to_string()
            };
            let on_click = move |_| {
                transport::sync_editor(
                    file.clone(),
                    start,
                    end,
                    nav.repo_root.get_untracked(),
                    qn.clone(),
                    false,
                );
                nav.cfg.update(|c| {
                    if let CfgPane::Ready(s) = c {
                        s.selected = Some(id);
                    }
                });
            };
            let tip = format!(
                "{} ({})",
                n.label,
                if n.calls.is_empty() {
                    "no calls".to_string()
                } else {
                    n.calls.join(", ")
                }
            );
            view! {
                <g class=class transform=format!("translate({},{})", p.x, p.y) on:click=on_click>
                    <rect width=BOX_W height=BOX_H rx="7" />
                    <text class="cfg-main" x="10" y="19">{fit_text(&main, 34)}</text>
                    <text class="cfg-meta" x="10" y="37">{fit_text(&meta, 38)}</text>
                    <title>{tip}</title>
                </g>
            }
            .into_any()
        })
        .collect();
    // The selected box's calls that are functions of this repository.
    let calls = selected
        .and_then(|id| cf.nodes.iter().find(|n| n.id == id))
        .map(|n| {
            if n.callees.is_empty() {
                return view! { <p class="hint">"This box calls no function of this repository."</p> }.into_any();
            }
            let here = CfgTarget {
                name: cf.function.clone(),
                file: file.clone(),
            };
            let chips: Vec<AnyView> = n
                .callees
                .iter()
                .map(|c| {
                    let qn = c.qualified_name.clone();
                    let here = here.clone();
                    let short = short_name(&qn);
                    let on_click = move |_| follow_call(nav, state, here.clone(), &qn);
                    view! { <button class="small" title=c.at.clone() on:click=on_click>{short}</button> }.into_any()
                })
                .collect();
            view! { <div class="cfg-calls"><span>"Calls:"</span>{chips}</div> }.into_any()
        })
        .unwrap_or_else(|| view! { <p class="hint">"Click a box to show its lines in the editor and the functions it calls."</p> }.into_any());
    view! {
        <svg class="cfg-svg" width=layout.width height=layout.height viewBox=format!("0 0 {} {}", layout.width, layout.height)>
            <defs>
                <marker id="cfg-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                    <path d="M 0 0 L 10 5 L 0 10 z" class="cfg-arrow" />
                </marker>
            </defs>
            {routes}
            {boxes}
        </svg>
        {calls}
    }
    .into_any()
}

/// Inside VS Code the editor already shows and follows the code, so the panel
/// drops what duplicates it: two columns (Explorer with the node card docked
/// under it, and the canvas), no side column (Overview, Suggestions and
/// Diagnostics have the Problems view and `Run Advice`), and the Code tab
/// becomes Explain, without the source lines.
fn compact_layout() -> bool {
    transport::host() == Host::VsCode
}

/// See `App`'s `pending_focus`.
type PendingFocus = Rc<RefCell<Option<FocusRequest>>>;

/// Select (and center on) the function an editor location names: the
/// innermost definition under the line, else the nearest one (the file's
/// first without a line), and mark the cursor line in the Code tab. When it
/// is already selected only the marker moves, so cursor following does not
/// reload the Code tab on every move inside one function. Never reveals in
/// the editor (see [`pick_node`]).
fn apply_focus(
    state: &Shared,
    nav: Nav,
    labels: RwSignal<Vec<LabelBox>>,
    status: RwSignal<String>,
    req: &FocusRequest,
) {
    let (target, api) = {
        let s = state.borrow();
        let Some(graph) = s.graph.as_ref() else {
            return;
        };
        let root = nav.repo_root.get_untracked();
        // By name first: after edits the editor's lines no longer match the graph's.
        let target = req
            .symbol
            .as_ref()
            .and_then(|s| node_named(graph, &root, &req.file, &s.name, &s.containers, s.line))
            .or_else(|| focus_target(graph, &root, &req.file, req.line));
        // A file with no functions but `pub use` items (a facade's lib.rs):
        // its public API is where to start (ADR 0001 step 3c).
        let api = match target {
            Some(_) => None,
            None => file_module(graph, &root, &req.file)
                .and_then(|m| public_api(graph, &m))
                .map(|a| ApiView::new(graph, a)),
        };
        (target, api)
    };
    let short = req.file.rsplit(['/', '\\']).next().unwrap_or(&req.file);
    if let Some(api) = api {
        status.set(format!(
            "{short} has no functions: listing what {} exposes ({} names) under API.",
            api.module,
            api.rows.len()
        ));
        nav.api.set(Some(api));
        nav.explorer_tab.set(ExplorerTab::Api);
        return;
    }
    let Some(id) = target else {
        status.set(format!(
            "No function from {short} in this graph (another language, or not analyzed yet)."
        ));
        return;
    };
    let idx = id.0 as usize;
    if nav.selected.get_untracked() != Some(idx) {
        nav.cursor.set(req.line);
        select_node(state, nav, labels, idx, true, true);
    } else if nav.cursor.get_untracked() != req.line {
        nav.cursor.set(req.line);
        if let Some(line) = req.line {
            let covered = matches!(
                nav.source.get_untracked(),
                SourcePane::Ready(ref s) if s.start_line <= line && line <= s.end_line
            );
            if covered {
                scroll_code_to_highlight();
            } else if let Some(card) = nav.card.get_untracked() {
                load_node_source(nav, idx, &card, false);
            }
        }
    }
    let name = nav
        .card
        .with_untracked(|c| c.as_ref().map(|c| c.name.clone()))
        .unwrap_or_default();
    status.set(match req.line {
        Some(line) => format!("Showing {name} — {short}:{line}"),
        None => format!("Showing {name} — first function in {short}"),
    });
    if req.cfg {
        if let Some(card) = nav.card.get_untracked() {
            open_cfg(nav, &card);
        }
    }
}

/// Node positions of the overlay's little animated graph (in a 160×84 box)
/// and its edges.
const LOAD_NODES: [(f32, f32); 6] = [
    (14.0, 42.0),
    (58.0, 14.0),
    (58.0, 70.0),
    (104.0, 42.0),
    (146.0, 18.0),
    (146.0, 66.0),
];
const LOAD_EDGES: [(usize, usize); 6] = [(0, 1), (0, 2), (1, 3), (2, 3), (3, 4), (3, 5)];

/// Inline style placing a 2px edge from node `a` to node `b`.
fn load_edge_style(a: usize, b: usize) -> String {
    let (x0, y0) = LOAD_NODES[a];
    let (x1, y1) = LOAD_NODES[b];
    let (dx, dy) = (x1 - x0, y1 - y0);
    format!(
        "left:{x0:.1}px;top:{y0:.1}px;width:{:.1}px;transform:rotate({:.3}rad);",
        (dx * dx + dy * dy).sqrt(),
        dy.atan2(dx)
    )
}

/// The overlay over the graph canvas while a load runs: an animated call
/// graph, the repository, the current stage and a progress bar; on failure
/// the error with Retry. Fades out (CSS) once the graph is presented.
#[component]
fn LoadOverlay(
    load: RwSignal<LoadState>,
    repo: RwSignal<String>,
    on_retry: impl FnMut(MouseEvent) + 'static,
) -> impl IntoView {
    // The card keeps the last state while the overlay fades out, so a
    // finished load fades at "done", not as an empty card.
    let shown = RwSignal::new(LoadState::Idle);
    Effect::new(move |_| {
        let l = load.get();
        if l != LoadState::Idle {
            shown.set(l);
        }
    });
    let visible = move || load.get() != LoadState::Idle;
    let running = move || matches!(shown.get(), LoadState::Running(_));
    let title = move || match shown.get() {
        LoadState::Running(r) if r.phase == "done" => "Graph ready",
        LoadState::Running(r) if r.cached => "Opening saved graph",
        LoadState::Running(_) => "Loading project graph — please wait",
        LoadState::Failed(_) => "Could not load the graph",
        LoadState::Cancelled => "Cancelled",
        LoadState::Idle => "",
    };
    let stage = move || match shown.get() {
        LoadState::Running(r) if r.phase.is_empty() => r.message,
        LoadState::Running(r) => format!("{} · {}", phase_label(&r.phase), r.message),
        _ => String::new(),
    };
    let fraction = move || match shown.get() {
        LoadState::Running(r) => r.fraction,
        _ => None,
    };
    let detail = move || match shown.get() {
        LoadState::Failed(e) => e,
        LoadState::Cancelled => "The analysis was stopped before the graph was ready.".into(),
        _ => String::new(),
    };
    let edges = LOAD_EDGES
        .iter()
        .enumerate()
        .map(|(i, &(a, b))| {
            let style = format!("{}animation-delay:{}ms;", load_edge_style(a, b), i * 180);
            view! { <span class="load-edge" style=style></span> }
        })
        .collect::<Vec<_>>();
    let nodes = LOAD_NODES
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| {
            let style = format!("left:{x:.1}px;top:{y:.1}px;animation-delay:{}ms;", i * 200);
            view! { <span class="load-node" style=style></span> }
        })
        .collect::<Vec<_>>();
    view! {
        <div
            class="load-overlay"
            class:visible=visible
            role="status"
            aria-live="polite"
        >
            <div class="load-card" class:failed=move || matches!(shown.get(), LoadState::Failed(_))>
                <div class="load-graph" class:hidden=move || !running()>{edges}{nodes}</div>
                <div class="load-title">{title}</div>
                <div class="load-repo" title=move || repo.get()>{move || repo.get()}</div>
                <div class="load-steps" class:hidden=move || !running()>
                    {move || {
                        match shown.get() {
                            LoadState::Running(r) => r.steps(),
                            _ => Vec::new(),
                        }
                            .into_iter()
                            .map(|(name, s)| {
                                view! {
                                    <span
                                        class="load-step"
                                        class:active=s == StepState::Active
                                        class:done=s == StepState::Done
                                    >
                                        {name}
                                    </span>
                                }
                            })
                            .collect::<Vec<_>>()
                    }}
                </div>
                <div class="load-stage" class:hidden=move || !running()>{stage}</div>
                <div
                    class="load-bar"
                    class:hidden=move || !running()
                    class:indeterminate=move || fraction().is_none()
                >
                    <div
                        class="fill"
                        style:width=move || {
                            fraction().map(|f| format!("{:.0}%", f * 100.0)).unwrap_or_default()
                        }
                    ></div>
                </div>
                <pre class="load-error" class:hidden=move || detail().is_empty()>{detail}</pre>
                <div class="load-actions" class:hidden=running>
                    <button type="button" class="primary" on:click=on_retry>"Retry"</button>
                    <button type="button" on:click=move |_| load.set(LoadState::Idle)>"Dismiss"</button>
                </div>
            </div>
        </div>
    }
}

// ---------------------------------------------------------------------------
// Explorer sidebar
// ---------------------------------------------------------------------------

fn entry_badge(kind: Option<EntryKind>) -> Option<AnyView> {
    kind.map(|k| {
        let (class, text) = match k {
            EntryKind::Main => ("badge main", "main"),
            EntryKind::Exported => ("badge export", "export"),
            EntryKind::PublicRoot => ("badge pub", "pub"),
            EntryKind::Root => ("badge root", "root"),
            EntryKind::Test => ("badge test", "test"),
        };
        view! { <span class=class title=entry_title(k)>{text}</span> }.into_any()
    })
}

fn entry_title(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Main => "program entry: where execution starts",
        EntryKind::Exported => {
            "exported across a foreign ABI and called by nobody here: a bootloader, \
             hardware trap vector, WASM host or FFI caller enters through it"
        }
        EntryKind::PublicRoot => "public item nobody calls internally: an API surface or handler",
        EntryKind::Root => "private item with no callers: dynamic dispatch or dead code",
        EntryKind::Test => "test with no callers",
    }
}

fn entry_group_title(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Main => "main",
        EntryKind::Exported => "exported entries",
        EntryKind::PublicRoot => "public roots",
        EntryKind::Root => "private roots",
        EntryKind::Test => "tests",
    }
}

/// The entry-point list, grouped by kind.
fn entries_view(entries: &[EntryRow], nav: Nav, go: &Rc<dyn Fn(usize, bool)>) -> AnyView {
    if entries.is_empty() {
        return view! { <p class="hint">"No entry points yet — analyze a repository."</p> }
            .into_any();
    }
    let mut groups: Vec<AnyView> = Vec::new();
    for kind in [
        EntryKind::Main,
        EntryKind::Exported,
        EntryKind::PublicRoot,
        EntryKind::Root,
        EntryKind::Test,
    ] {
        let items: Vec<&EntryRow> = entries.iter().filter(|e| e.kind == kind).collect();
        if items.is_empty() {
            continue;
        }
        let total = items.len();
        let rows: Vec<AnyView> = items
            .iter()
            .take(ENTRIES_PER_KIND)
            .map(|e| {
                let idx = e.node;
                let go = go.clone();
                let name = e.name.clone();
                let location = e.location.clone();
                let reach = e.reach.map(|r| format!("reaches {r} fn"));
                view! {
                    <div
                        class=move || format!("row fn{}", if nav.selected.get() == Some(idx) { " selected" } else { "" })
                        title=location.clone()
                        on:click=move |_| go(idx, true)
                    >
                        <span class="label">{name}</span>
                        {reach.map(|r| view! { <span class="cc">{r}</span> })}
                    </div>
                }
                .into_any()
            })
            .collect();
        let more = (total > ENTRIES_PER_KIND).then(
            || view! { <div class="more">{format!("… {} more", total - ENTRIES_PER_KIND)}</div> },
        );
        groups.push(
            view! {
                <div class="group">
                    <span>{entry_group_title(kind)}</span>
                    <span class="count">{total}</span>
                </div>
                {rows}
                {more}
            }
            .into_any(),
        );
    }
    groups.into_any()
}

/// The API view: one row per exposed name with its kind and function count;
/// a row with a function selects it.
fn api_list_view(api: Option<&ApiView>, nav: Nav, go: &Rc<dyn Fn(usize, bool)>) -> AnyView {
    let Some(api) = api else {
        return view! {
            <p class="hint">
                "Focus a crate's lib.rs (Open Graph Here or Reveal in Graph) to list what it exposes: "
                "its pub use re-exports and public items."
            </p>
        }
        .into_any();
    };
    let rows: Vec<AnyView> = api
        .rows
        .iter()
        .map(|r| {
            let kind = r.kind.as_str();
            let count = (r.kind != ApiKind::Item).then(|| format!("{} fn", r.functions));
            let title = match &r.via {
                Some(v) => format!("{} · via {v}", r.path),
                None => r.path.clone(),
            };
            let label = r.name.clone();
            match r.node {
                Some(idx) => {
                    let go = go.clone();
                    view! {
                        <div
                            class=move || format!("row fn{}", if nav.selected.get() == Some(idx) { " selected" } else { "" })
                            title=title
                            on:click=move |_| go(idx, true)
                        >
                            <span class="cc">{kind}</span>
                            <span class="label">{label}</span>
                            {count.map(|c| view! { <span class="cc">{c}</span> })}
                        </div>
                    }
                    .into_any()
                }
                None => view! {
                    <div class="row" title=title>
                        <span class="cc">{kind}</span>
                        <span class="label">{label}</span>
                    </div>
                }
                .into_any(),
            }
        })
        .collect();
    let total = api.rows.len();
    view! {
        <div class="group">
            <span>{format!("{} exposes", api.module)}</span>
            <span class="count">{total}</span>
        </div>
        {rows}
    }
    .into_any()
}

/// One outline row: a collapsible scope or a clickable function.
/// One run-tree row. Clicking it selects the function *and* opens it, since
/// walking down what runs is the whole point of this tree; the twisty alone
/// closes an open row.
fn run_row_view(
    r: RunRow,
    run_open: RwSignal<OpenPaths>,
    nav: Nav,
    go: Rc<dyn Fn(usize, bool)>,
) -> AnyView {
    let indent = format!("padding-left:{}px", 6 + r.depth * 14);
    let idx = r.node;
    let twisty = if !r.expandable {
        ""
    } else if r.open {
        "▾"
    } else {
        "▸"
    };
    let (select_path, toggle_path) = (r.path.clone(), r.path.clone());
    let expandable = r.expandable;
    let class = format!(
        "row fn{}{}",
        if r.spawned { " spawned" } else { "" },
        if r.depth == 0 { " root" } else { "" }
    );
    let badge = r
        .badge
        .map(|(cls, text)| view! { <span class=format!("badge {cls}")>{text}</span> });
    view! {
        <div
            class=move || format!("{class}{}", if nav.selected.get() == Some(idx) { " selected" } else { "" })
            style=indent
            title=r.detail
            on:click=move |_| {
                go(idx, true);
                if expandable {
                    run_open.update(|o| {
                        o.insert(select_path.clone());
                    });
                }
            }
        >
            <span
                class="twisty"
                on:click=move |ev| {
                    ev.stop_propagation();
                    run_open.update(|o| {
                        if !o.remove(&toggle_path) {
                            o.insert(toggle_path.clone());
                        }
                    });
                }
            >
                {twisty}
            </span>
            {r.spawned.then(|| view! { <span class="via" title="starts a new thread or task">"⇉"</span> })}
            <span class="label">{r.name}</span>
            {badge}
            {r.recursive.then(|| view! { <span class="recur" title="recursive: already on this path">"↺"</span> })}
        </div>
    }
    .into_any()
}

fn row_view(
    r: Row,
    expanded: RwSignal<HashSet<usize>>,
    nav: Nav,
    go: Rc<dyn Fn(usize, bool)>,
) -> AnyView {
    let indent = format!("padding-left:{}px", 6 + r.depth * 14);
    if r.is_scope {
        let id = r.id;
        let label = r.label;
        let functions = r.functions;
        let entries = r.entries;
        view! {
            <div
                class="row scope"
                style=indent
                on:click=move |_| {
                    expanded.update(|s| {
                        if !s.remove(&id) {
                            s.insert(id);
                        }
                    });
                }
            >
                <span class="twisty">{move || if expanded.with(|s| s.contains(&id)) { "▾" } else { "▸" }}</span>
                <span class="label">{label}</span>
                <span class="count">{functions}</span>
                {(entries > 0).then(|| view! { <span class="badge entry" title="entry points inside">{entries}</span> })}
            </div>
        }
        .into_any()
    } else {
        let idx = r.node.unwrap_or(0);
        let label = r.label;
        let cc = r.cyclomatic;
        let badge = entry_badge(r.entry);
        view! {
            <div
                class=move || format!("row fn{}", if nav.selected.get() == Some(idx) { " selected" } else { "" })
                style=indent
                on:click=move |_| go(idx, true)
            >
                <span class="label">{label}</span>
                {badge}
                <span class="cc" title="cyclomatic complexity">{format!("cc {cc}")}</span>
            </div>
        }
        .into_any()
    }
}

/// The Explorer's three views of one codebase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExplorerTab {
    /// What runs: a tree rooted at every place control begins.
    Run,
    /// How it is organised: crate ▸ module ▸ function.
    Outline,
    /// Every entry point, including a library's uncalled public API.
    Entries,
    /// What one module exposes: its re-exports and own public items.
    Api,
}

#[component]
fn ExplorerPane(
    explorer: RwSignal<ExplorerData>,
    expanded: RwSignal<HashSet<usize>>,
    run_open: RwSignal<OpenPaths>,
    tree_query: RwSignal<String>,
    nav: Nav,
    actions: ActionsHandle,
) -> impl IntoView {
    let tab = nav.explorer_tab;
    let tab_button = move |t: ExplorerTab, label: &'static str, title: &'static str| {
        view! {
            <button
                class=move || if tab.get() == t { "tab active" } else { "tab" }
                title=title
                on:click=move |_| tab.set(t)
            >
                {label}
            </button>
        }
    };
    // Visible rows: the pruned tree while searching, else the expanded subset.
    let rows = Memo::new(move |_| {
        let q = tree_query.get();
        explorer.with(|ex| {
            if filter_is_active(&q) {
                let pruned = ex.outline.prune(&q);
                let mut rows = Vec::new();
                for r in &pruned.roots {
                    flatten_into(r, None, &mut rows);
                }
                rows
            } else {
                expanded.with(|open| visible_rows(&ex.rows, open))
            }
        })
    });
    let totals = move || {
        explorer.with(|ex| format!("{} fn · {} scopes", ex.outline.functions, ex.outline.scopes))
    };
    let expand_all = move |_| {
        let all: HashSet<usize> = explorer.with(|ex| {
            ex.rows
                .iter()
                .filter(|r| r.is_scope)
                .map(|r| r.id)
                .collect()
        });
        expanded.set(all);
    };
    let collapse_all = move |_| {
        let roots: HashSet<usize> = explorer.with(|ex| {
            ex.rows
                .iter()
                .filter(|r| r.is_scope && r.depth == 0)
                .map(|r| r.id)
                .collect()
        });
        expanded.set(roots);
    };

    let run_tree = move || {
        let roots = explorer.with(|ex| ex.roots.clone());
        if roots.is_empty() {
            return view! {
                <p class="hint">
                    "No program entry, export or spawned thread — this looks like a library. "
                    "Its public API is under Entries; its structure under Outline."
                </p>
            }
            .into_any();
        }
        let open = run_open.get();
        let rows = actions.with_value(|a| (a.run_rows)(&roots, &open));
        let capped = rows.len() >= RUN_ROWS_MAX;
        let go = actions.with_value(|a| a.go.clone());
        let views: Vec<AnyView> = rows
            .into_iter()
            .map(|r| run_row_view(r, run_open, nav, go.clone()))
            .collect();
        view! {
            <div>
                {views}
                {capped.then(|| view! { <p class="more">"…more rows than shown; collapse a branch to see the rest"</p> })}
            </div>
        }
        .into_any()
    };

    view! {
        <aside class="explorer">
            <div class="tabs">
                {tab_button(ExplorerTab::Run, "Run tree", "What runs: main, exported entry points and spawned threads, and what each calls")}
                {tab_button(ExplorerTab::Outline, "Outline", "How the code is organised: crate, module, function")}
                {tab_button(ExplorerTab::Entries, "Entries", "Every entry point, including a library's public API")}
                {tab_button(ExplorerTab::Api, "API", "What a crate exposes: its pub use re-exports and public items. Focus a crate's lib.rs to fill it")}
            </div>
            <div class="card entries api" style:display=move || if tab.get() == ExplorerTab::Api { "block" } else { "none" }>
                {move || {
                    let go = actions.with_value(|a| a.go.clone());
                    nav.api.with(|api| api_list_view(api.as_ref(), nav, &go))
                }}
            </div>
            <div class="card run" style:display=move || if tab.get() == ExplorerTab::Run { "flex" } else { "none" }>
                <div class="outline-head">
                    <h3>"Run tree"</h3>
                    <span class="hint">"▸ opens · ⇉ starts a thread"</span>
                </div>
                <div class="tree run-tree">{run_tree}</div>
            </div>
            <div class="card entries" style:display=move || if tab.get() == ExplorerTab::Entries { "block" } else { "none" }>
                <h3>"Entry points"</h3>
                {move || {
                    let go = actions.with_value(|a| a.go.clone());
                    explorer.with(|ex| entries_view(&ex.entries, nav, &go))
                }}
            </div>
            <div class="card outline" style:display=move || if tab.get() == ExplorerTab::Outline { "flex" } else { "none" }>
                <div class="outline-head">
                    <h3>"Outline"</h3>
                    <span class="hint">{totals}</span>
                </div>
                <div class="outline-tools">
                    <input
                        class="search"
                        type="search"
                        placeholder="filter functions…"
                        prop:value=move || tree_query.get()
                        on:input=move |ev| tree_query.set(target_value(&ev))
                    />
                    <button class="small" on:click=expand_all title="Expand all scopes">"+"</button>
                    <button class="small" on:click=collapse_all title="Collapse to crates">"−"</button>
                </div>
                <div class="tree">
                    {move || {
                        let go = actions.with_value(|a| a.go.clone());
                        rows.get()
                            .into_iter()
                            .map(|r| row_view(r, expanded, nav, go.clone()))
                            .collect::<Vec<_>>()
                    }}
                </div>
            </div>
        </aside>
    }
}

// ---------------------------------------------------------------------------
// Detail pane
// ---------------------------------------------------------------------------

fn call_tag(c: &CallRef) -> String {
    let mut s = edge_kind_str(c.kind).to_string();
    if c.count > 1 {
        s.push_str(&format!(" ×{}", c.count));
    }
    if c.call_site.start_line > 0 {
        s.push_str(&format!(" · L{}", c.call_site.start_line));
    }
    s
}

/// A clickable caller/callee list capped at `CALLS_SHOWN`.
fn calls_view(calls: &[CallRef], arrow: &'static str, go: &Rc<dyn Fn(usize, bool)>) -> AnyView {
    let total = calls.len();
    let rows: Vec<AnyView> = calls
        .iter()
        .take(CALLS_SHOWN)
        .map(|c| {
            let idx = c.id.0 as usize;
            let go = go.clone();
            let name = c.qualified_name.clone();
            let tag = call_tag(c);
            let ext = c.external;
            view! {
                <li class=if ext { "call ext" } else { "call" } on:click=move |_| go(idx, true)>
                    <span class="arrow">{arrow}</span>
                    <span class="name">{name}</span>
                    <span class="tag">{tag}</span>
                </li>
            }
            .into_any()
        })
        .collect();
    let more = (total > CALLS_SHOWN)
        .then(|| view! { <li class="more">{format!("… {} more", total - CALLS_SHOWN)}</li> });
    view! { <ul class="calls">{rows}{more}</ul> }.into_any()
}

/// Recursive call-tree rows.
fn tree_view(item: &TreeItem, go: &Rc<dyn Fn(usize, bool)>) -> AnyView {
    let idx = item.node;
    let go_click = go.clone();
    let name = item.name.clone();
    let location = item.location.clone();
    let class = match (item.external, item.repeat) {
        (true, _) => "call ext",
        (false, true) => "call repeat",
        _ => "call",
    };
    let repeat = item.repeat.then(
        || view! { <span class="tag" title="already expanded above (or a cycle)">"↺"</span> },
    );
    let children: Vec<AnyView> = item.children.iter().map(|c| tree_view(c, go)).collect();
    let more = (item.truncated > 0)
        .then(|| view! { <li class="more">{format!("… {} more", item.truncated)}</li> });
    let sub = (!children.is_empty() || item.truncated > 0)
        .then(|| view! { <ul class="calltree">{children}{more}</ul> });
    view! {
        <li class=class>
            <div class="tree-row" title=location on:click=move |_| go_click(idx, true)>
                <span class="arrow">"→"</span>
                <span class="name">{name}</span>
                {repeat}
            </div>
            {sub}
        </li>
    }
    .into_any()
}

fn flow_diagram_svg(layout: &CallTreeLayout, go: Rc<dyn Fn(usize, bool)>) -> AnyView {
    use flow_diagram::{FLOW_NODE_W, NODE_H};
    let w = layout.width;
    let h = layout.height;
    let edges: Vec<AnyView> = layout
        .edges
        .iter()
        .map(|&(a, b)| {
            let (pa, pb) = (&layout.nodes[a], &layout.nodes[b]);
            let y1 = pa.y + NODE_H;
            let y2 = pb.y;
            let mid = (y1 + y2) * 0.5;
            view! {
                <path
                    class="flow-edge"
                    d=format!("M {} {} C {} {} {} {} {} {}", pa.x, y1, pa.x, mid, pb.x, mid, pb.x, y2)
                    fill="none"
                />
            }
            .into_any()
        })
        .collect();
    let nodes: Vec<AnyView> = layout
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let idx = n.graph_index;
            let go_click = go.clone();
            let class = if n.external {
                "flow-node ext"
            } else if n.repeat {
                "flow-node repeat"
            } else if i == 0 {
                "flow-node root"
            } else {
                "flow-node"
            };
            let x = n.x;
            let y = n.y;
            let title = n.name.clone();
            view! {
                <g
                    class=class
                    transform=format!("translate({},{})", x - FLOW_NODE_W * 0.5, y)
                    on:click=move |_| go_click(idx, true)
                >
                    <rect class="flow-rect" width=FLOW_NODE_W height=NODE_H rx="5" />
                    <text class="flow-label" x=FLOW_NODE_W * 0.5 y=NODE_H * 0.62 text-anchor="middle">{n.name.clone()}</text>
                    <title>{title}</title>
                </g>
            }
            .into_any()
        })
        .collect();
    view! {
        <svg class="flow-svg" viewBox=format!("0 0 {} {}", w, h) width="100%" height=h>
            {edges}
            {nodes}
        </svg>
    }
    .into_any()
}

#[component]
fn FlowTab(nav: Nav, actions: ActionsHandle, root_name: String) -> impl IntoView {
    view! {
        <div class="detail-flow">
            <div class="flow-trace">
                <div class="flow-head">
                    <h4>"Trace"</h4>
                    <button
                        class="small"
                        on:click=move |_| actions.with_value(|x| x.trace.clone())()
                        title="Use this node as the flow source; then pick a target"
                    >"trace from here"</button>
                    {move || nav.anchor.get().map(|_| view! {
                        <button
                            class="small"
                            on:click=move |_| actions.with_value(|x| x.clear_flow.clone())()
                            title="Forget the flow source"
                        >"clear"</button>
                    })}
                </div>
                {move || {
                    let anchor = nav.anchor.get();
                    let chain = nav.chain.get();
                    let go = actions.with_value(|x| x.go.clone());
                    match anchor {
                        None => view! { <p class="hint">"Set a source, then pick a target to see the shortest call path."</p> }.into_any(),
                        Some(a) if nav.selected.get() == Some(a) => view! {
                            <p class="hint">{format!("source: {} — pick a target.", nav.anchor_name.get())}</p>
                        }.into_any(),
                        Some(_) if chain.is_empty() => view! {
                            <p class="hint warn">{format!("no call path to/from {}.", nav.anchor_name.get())}</p>
                        }.into_any(),
                        Some(_) => {
                            let items: Vec<AnyView> = chain
                                .iter()
                                .enumerate()
                                .map(|(i, h)| {
                                    let go_h = go.clone();
                                    let idx = h.node;
                                    view! {
                                        <span>
                                            {(i > 0).then(|| view! { <span class="sep">" → "</span> })}
                                            <span class="hop" on:click=move |_| go_h(idx, true)>{h.name.clone()}</span>
                                        </span>
                                    }.into_any()
                                })
                                .collect();
                            view! { <div class="chain">{items}</div> }.into_any()
                        }
                    }
                }}
            </div>
            <h4>"Call flow"</h4>
            {move || {
                let go = actions.with_value(|x| x.go.clone());
                match nav.tree.get() {
                    None => view! { <p class="hint">"Select a node to see its call flow."</p> }.into_any(),
                    Some(t) if t.children.is_empty() && t.truncated == 0 => view! {
                        <p class="hint">{format!("Leaf: no callees in the analyzed graph (depth {TREE_DEPTH}, width {TREE_WIDTH}).")}</p>
                    }.into_any(),
                    Some(t) => {
                        let truncated = t.truncated;
                        let flow_root = FlowTreeNode {
                            graph_index: t.node,
                            name: root_name.clone(),
                            repeat: false,
                            external: t.external,
                            children: t.children.iter().map(tree_to_flow).collect(),
                        };
                        let layout = flow_diagram::layout_call_tree(&flow_root);
                        let svg = flow_diagram_svg(&layout, go);
                        let more = (truncated > 0)
                            .then(|| view! { <p class="hint more-trunc">{format!("… {truncated} more callee(s) not shown")}</p> });
                        view! {
                            <div class="flow-diagram-wrap">
                                <p class="hint diagram-cap">"Callees from this function (bounded tree)."</p>
                                {svg}
                                {more}
                            </div>
                        }.into_any()
                    }
                }
            }}
        </div>
    }
}

#[component]
fn DetailPane(nav: Nav, actions: ActionsHandle) -> impl IntoView {
    move || {
        let a = actions.get_value();
        nav.card.get().map(|card| {
            let go = a.go.clone();
            let flags = (!card.flags.is_empty())
                .then(|| view! { <div class="flags">{card.flags.join(" · ")}</div> });
            let badge = entry_badge(card.entry);
            let inputs = calls_view(&card.inputs, "←", &go);
            let outputs = calls_view(&card.outputs, "→", &go);
            let m = card.metrics;
            let (fan_in, fan_out) = (card.fan_in, card.fan_out);
            let (n_in, n_out) = (card.inputs.len(), card.outputs.len());
            let full_location = card.location();
            let meta = format!("{} · {}", kind_str(card.kind), compact_location(&full_location));

            let back = a.back.clone();
            let locate = a.locate.clone();
            let clear = a.clear.clone();
            let tab = nav.detail_tab;
            let on_details = move |_| tab.set(DetailTab::Details);
            let on_flow = move |_| tab.set(DetailTab::Flow);
            let on_code = {
                let tab = nav.detail_tab;
                move |_| {
                    tab.set(DetailTab::Code);
                    if let (Some(idx), Some(card)) =
                        (nav.selected.get_untracked(), nav.card.get_untracked())
                    {
                        if matches!(
                            nav.source.get_untracked(),
                            SourcePane::Idle | SourcePane::Error(_)
                        ) {
                            load_node_source(nav, idx, &card, false);
                        }
                    }
                }
            };
            let qname = card.qualified_name.clone();
            let reveal = (transport::can_reveal() && !card.file.is_empty()).then(|| {
                let file = card.file.clone();
                let qn = card.qualified_name.clone();
                let (line, end_line) = (card.line, card.end_line);
                let on_reveal = move |_| {
                    let (file, qn) = (file.clone(), qn.clone());
                    let root = nav.repo_root.get_untracked();
                    spawn_local(async move {
                        if let Err(e) =
                            transport::reveal_in_editor(file, line, end_line, root, qn).await
                        {
                            web_sys::console::warn_1(&e.into());
                        }
                    });
                };
                view! {
                    <button class="small" on:click=on_reveal title="Open this definition in the editor">"↗"</button>
                }
            });

            let cfg_button = (!card.file.is_empty()).then(|| {
                let card = card.clone();
                view! {
                    <button class="small" on:click=move |_| open_cfg(nav, &card) title="Control-flow diagram of this function: branches, loops, early exits">"◇"</button>
                }
            });

            view! {
                <div class="card detail">
                    <div class="detail-head">
                        <h3>"Node"</h3>
                        <div class="actions">
                            {cfg_button}
                            {reveal}
                            <button class="small" on:click=move |_| back() disabled=move || nav.history.with(|h| h.is_empty()) title="Back to the previous node">"◀"</button>
                            <button class="small" on:click=move |_| locate() title="Center the view on this node">"⌖"</button>
                            <button class="small" on:click=move |_| clear() title="Clear selection">"✕"</button>
                        </div>
                    </div>
                    <div class="qname">{card.qualified_name.clone()}</div>
                    <div class="meta" title=full_location.clone()>{meta}{badge}</div>
                    {flags}
                    <div class="detail-tabs">
                        <button
                            class=move || if tab.get() == DetailTab::Details { "tab active" } else { "tab" }
                            on:click=on_details
                        >"Details"</button>
                        <button
                            class=move || if tab.get() == DetailTab::Flow { "tab active" } else { "tab" }
                            on:click=on_flow
                        >"Flow"</button>
                        <button
                            class=move || if tab.get() == DetailTab::Code { "tab active" } else { "tab" }
                            on:click=on_code
                        >{if compact_layout() { "Explain" } else { "Code" }}</button>
                    </div>

                    <div class="detail-details" style:display=move || if tab.get() == DetailTab::Details { "block" } else { "none" }>
                    <ul class="stats compact">
                        <li><span>"complexity"</span><b>{m.cyclomatic}</b></li>
                        <li><span>"fan-in / out"</span><b>{format!("{fan_in} / {fan_out}")}</b></li>
                        <li><span>"LOC"</span><b>{m.lines_of_code}</b></li>
                        <li><span>"params"</span><b>{m.parameters}</b></li>
                        <li><span>"nesting"</span><b>{m.max_nesting}</b></li>
                        <li><span>"allocs"</span><b>{m.allocations}</b></li>
                    </ul>

                    <div class="flow">
                        <div class="flow-head">
                            <h4>"Flow"</h4>
                            <button class="small" on:click=move |_| actions.with_value(|x| x.trace.clone())() title="Use this node as the flow source; then pick a target">"trace from here"</button>
                            {move || nav.anchor.get().map(|_| {
                                let clear_flow = actions.with_value(|x| x.clear_flow.clone());
                                view! { <button class="small" on:click=move |_| clear_flow() title="Forget the flow source">"clear"</button> }
                            })}
                        </div>
                        {move || {
                            let anchor = nav.anchor.get();
                            let chain = nav.chain.get();
                            let go = actions.with_value(|x| x.go.clone());
                            match anchor {
                                None => view! { <p class="hint">"Set a source, then click any node (canvas, outline or a callee) to see the shortest call path between them."</p> }.into_any(),
                                Some(a) if nav.selected.get() == Some(a) => view! {
                                    <p class="hint">{format!("source: {} — now pick a target.", nav.anchor_name.get())}</p>
                                }.into_any(),
                                Some(_) if chain.is_empty() => view! {
                                    <p class="hint warn">{format!("no call path between {} and this node, in either direction. Often a dynamic call (trait object, function pointer, closure) or one fast mode could not resolve — try semantic.", nav.anchor_name.get())}</p>
                                }.into_any(),
                                Some(_) => {
                                    let hops = chain.len() - 1;
                                    let heading = match nav.flow.get() {
                                        FlowKind::Upstream => format!("{hops} hop(s) — this node reaches the source"),
                                        _ => format!("{hops} hop(s)"),
                                    };
                                    let items: Vec<AnyView> = chain
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, h)| {
                                            let go = go.clone();
                                            let idx = h.node;
                                            view! {
                                                <span>
                                                    {(i > 0).then(|| view! { <span class="sep">" → "</span> })}
                                                    <span class="hop" on:click=move |_| go(idx, true)>{h.name}</span>
                                                </span>
                                            }.into_any()
                                        })
                                        .collect();
                                    view! {
                                        <div class="chain">
                                            <div class="hint">{heading}</div>
                                            {items}
                                        </div>
                                    }.into_any()
                                }
                            }
                        }}
                    </div>

                    <h4>{format!("Inputs — {n_in} caller(s)")}</h4>
                    {inputs}
                    <h4>{format!("Outputs — {n_out} callee(s)")}</h4>
                    {outputs}

                    <h4>"Calls below"</h4>
                    {move || {
                        let go = actions.with_value(|x| x.go.clone());
                        nav.tree.get().map(|t| {
                            if t.children.is_empty() && t.truncated == 0 {
                                view! { <p class="hint">"Leaf: calls nothing in the analyzed code."</p> }.into_any()
                            } else {
                                let rows: Vec<AnyView> = t.children.iter().map(|c| tree_view(c, &go)).collect();
                                let more = (t.truncated > 0)
                                    .then(|| view! { <li class="more">{format!("… {} more", t.truncated)}</li> });
                                view! { <ul class="calltree root">{rows}{more}</ul> }.into_any()
                            }
                        })
                    }}
                    </div>
                    <div class="detail-flow-pane" style:display=move || if tab.get() == DetailTab::Flow { "block" } else { "none" }>
                        <FlowTab nav=nav actions=actions root_name=qname />
                    </div>
                    <div class="detail-code" style:display=move || if tab.get() == DetailTab::Code { "block" } else { "none" }>
                        {move || source_code_view(nav, &card, &full_location)}
                    </div>
                </div>
            }
        })
    }
}

/// Assemble the JSON context sent to the LLM explainer.
fn build_explain_context(
    card: &NodeCard,
    snip: &SourceSnippet,
    tree: Option<&TreeItem>,
) -> ExplainContext {
    let source = snip
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let callers = card
        .inputs
        .iter()
        .take(5)
        .map(|c| c.qualified_name.clone())
        .collect();
    let callees = card
        .outputs
        .iter()
        .take(5)
        .map(|c| c.qualified_name.clone())
        .collect();
    let call_tree_summary = tree.and_then(|t| {
        if t.children.is_empty() {
            None
        } else {
            let names: Vec<String> = t.children.iter().map(|c| c.name.clone()).collect();
            Some(format!("→ {}", names.join(", ")))
        }
    });
    let m = card.metrics;
    ExplainContext {
        qualified_name: card.qualified_name.clone(),
        kind: kind_str(card.kind).to_string(),
        file: card.file.clone(),
        start_line: card.line,
        end_line: card.end_line,
        metrics: ExplainMetrics {
            cyclomatic: m.cyclomatic,
            lines_of_code: m.lines_of_code,
            parameters: m.parameters,
            max_nesting: m.max_nesting,
            allocations: m.allocations,
        },
        fan_in: card.fan_in,
        fan_out: card.fan_out,
        callers,
        callees,
        source,
        call_tree_summary,
    }
}

/// Markdown block copied for Claude (frontend-only, no API call).
fn format_explain_markdown(
    card: &NodeCard,
    snip: &SourceSnippet,
    tree: Option<&TreeItem>,
) -> String {
    let m = card.metrics;
    let mut md = format!(
        "# Function: `{}`\n\n\
         **Kind:** {}  \n\
         **Location:** {}:{}-{}  \n\
         **Fan-in / fan-out:** {} / {}  \n\
         **Metrics:** cyclomatic={}, LOC={}, params={}, nesting={}, allocations={}\n",
        card.qualified_name,
        kind_str(card.kind),
        card.file,
        card.line,
        card.end_line,
        card.fan_in,
        card.fan_out,
        m.cyclomatic,
        m.lines_of_code,
        m.parameters,
        m.max_nesting,
        m.allocations,
    );
    if !card.inputs.is_empty() {
        md.push_str("\n## Callers (top 5)\n");
        for c in card.inputs.iter().take(5) {
            md.push_str(&format!("- `{}`\n", c.qualified_name));
        }
    }
    if !card.outputs.is_empty() {
        md.push_str("\n## Callees (top 5)\n");
        for c in card.outputs.iter().take(5) {
            md.push_str(&format!("- `{}`\n", c.qualified_name));
        }
    }
    if let Some(t) = tree {
        if !t.children.is_empty() {
            md.push_str("\n## Call tree (one level)\n");
            for c in &t.children {
                md.push_str(&format!("- `{}`\n", c.name));
            }
        }
    }
    md.push_str("\n## Source\n\n```rust\n");
    for line in &snip.lines {
        md.push_str(&line.text);
        md.push('\n');
    }
    md.push_str("```\n");
    md
}

async fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let window = web_sys::window().ok_or_else(|| "no window".to_string())?;
    let clipboard = window.navigator().clipboard();
    JsFuture::from(clipboard.write_text(text))
        .await
        .map_err(|e| format!("clipboard write failed: {e:?}"))?;
    Ok(())
}

fn cache_source_hint(nav: Nav) -> Option<&'static str> {
    if !nav.analysis_from_cache.get_untracked() {
        return None;
    }
    Some(
        "Loaded from cache — source spans and diagnostics may be incomplete vs a full analyze. \
         Uncheck \"cached\" and run Analyze for fresh results.",
    )
}

/// The Code tab: monospace snippet with line numbers and the node's span highlighted.
fn source_code_view(nav: Nav, card: &NodeCard, location: &str) -> AnyView {
    let cache_hint = cache_source_hint(nav);
    match nav.source.get() {
        SourcePane::Idle => {
            if let Some(hint) = cache_hint {
                view! {
                    <p class="hint warn code-status">{hint}</p>
                }
                .into_any()
            } else {
                view! { <p class="hint code-status">"Select a node to view its source, or switch here after selecting on the canvas."</p> }.into_any()
            }
        }
        SourcePane::Loading => {
            view! { <p class="hint code-status">"Loading source…"</p> }.into_any()
        }
        SourcePane::External => view! {
            <p class="hint code-status">"No source file — this node is external or unresolved."</p>
            {cache_hint.map(|h| view! { <p class="hint warn code-status">{h}</p> })}
        }
        .into_any(),
        SourcePane::Error(msg) => view! {
            <p class="hint warn code-status">{msg.clone()}</p>
            {cache_hint.map(|h| view! { <p class="hint warn code-status">{h}</p> })}
        }
        .into_any(),
        SourcePane::Ready(snip) => {
            // The node's span as the host located it (in VS Code, relocated
            // in the live document), not the graph's lines.
            let (span_start, span_end) = (snip.highlight_start, snip.highlight_end);
            let changed_hint = nav.source_changed.get_untracked().then(|| {
                view! {
                    <p class="hint warn code-status" title="The graph still has the analyzed version; lines here are the editor's">
                        "File changed since analysis — Analyze to refresh the graph."
                    </p>
                }
            });
            let header = format!("{}:{}-{}", compact_location(location), span_start, span_end);
            let linked = transport::can_reveal();
            // Clicking a line moves the editor there; clicking the header, to
            // the definition.
            let reveal_line = {
                let file = card.file.clone();
                let qn = card.qualified_name.clone();
                move |line: u32, end_line: u32| {
                    nav.cursor.set(Some(line));
                    transport::sync_editor(
                        file.clone(),
                        line,
                        end_line,
                        nav.repo_root.get_untracked(),
                        qn.clone(),
                        false,
                    );
                }
            };
            let rows: Vec<AnyView> = snip
                .lines
                .iter()
                .map(|line| {
                    let n = line.number;
                    let hl = n >= span_start && n <= span_end;
                    let cls = move || match (hl, nav.cursor.get() == Some(n)) {
                        (true, true) => "code-line hl cursor",
                        (false, true) => "code-line cursor",
                        (true, false) => "code-line hl",
                        (false, false) => "code-line",
                    };
                    let reveal_line = reveal_line.clone();
                    let on_line = move |_| {
                        if linked {
                            reveal_line(n, n);
                        }
                    };
                    view! {
                        <div class=cls on:click=on_line>
                            <span class="ln">{n}</span>
                            <span class="src">{line.text.clone()}</span>
                        </div>
                    }
                    .into_any()
                })
                .collect();
            let on_head = {
                let reveal_line = reveal_line.clone();
                move |_| {
                    if linked {
                        reveal_line(span_start, span_end);
                    }
                }
            };
            let provider = nav.explain_provider;
            let on_provider = move |ev: web_sys::Event| {
                let value = ev
                    .target()
                    .and_then(|t| t.dyn_into::<web_sys::HtmlSelectElement>().ok())
                    .map(|el| el.value())
                    .unwrap_or_default();
                let p = match value.as_str() {
                    "gemini" => ExplainProvider::Gemini,
                    "copy" => ExplainProvider::Copy,
                    _ => ExplainProvider::Ollama,
                };
                provider.set(p);
            };
            let snip_for_explain = snip.clone();
            let card_for_explain = card.clone();
            let on_explain = move |_| {
                let prov = nav.explain_provider.get_untracked();
                let tree = nav.tree.get_untracked();
                let idx = nav.selected.get_untracked();
                if prov == ExplainProvider::Copy {
                    let md = format_explain_markdown(
                        &card_for_explain,
                        &snip_for_explain,
                        tree.as_ref(),
                    );
                    spawn_local(async move {
                        match copy_to_clipboard(&md).await {
                            Ok(()) => nav.explanation.set(ExplanationPane::Ready(
                                "Copied markdown context to clipboard — paste into Claude.".into(),
                            )),
                            Err(e) => nav.explanation.set(ExplanationPane::Error(e)),
                        }
                    });
                    return;
                }
                let ctx =
                    build_explain_context(&card_for_explain, &snip_for_explain, tree.as_ref());
                let api = prov.api_name().unwrap().to_string();
                nav.explanation.set(ExplanationPane::Loading);
                spawn_local(async move {
                    let result = transport::active().explain_function(ctx, api).await;
                    if nav.selected.get_untracked() != idx {
                        return;
                    }
                    nav.explanation.set(match result {
                        Ok(text) => ExplanationPane::Ready(text),
                        Err(e) => ExplanationPane::Error(e),
                    });
                });
            };
            let explain_label = move || {
                if nav.explanation.get() == ExplanationPane::Loading {
                    "Explaining…"
                } else if nav.explain_provider.get() == ExplainProvider::Copy {
                    "Copy"
                } else {
                    "Explain"
                }
            };
            let partial = snip.start_line > 1 || snip.lines.len() >= 500;
            let card_for_full = card.clone();
            let on_full = move |_| {
                if let Some(idx) = nav.selected.get_untracked() {
                    load_node_source(nav, idx, &card_for_full, true);
                }
            };
            view! {
                <div class="code-pane">
                    <div class="code-head-row">
                        <div
                            class=if linked { "code-head linked" } else { "code-head" }
                            title=if linked { format!("{} — open the definition in the editor", snip.file) } else { snip.file.clone() }
                            on:click=on_head
                        >{header}</div>
                        <div class="explain-bar">
                            {partial.then(|| view! {
                                <button class="small" on:click=on_full title="Load the full file (up to 500 lines)">"Full file"</button>
                            })}
                            <select
                                class="explain-provider"
                                on:change=on_provider
                                prop:value=move || match nav.explain_provider.get() {
                                    ExplainProvider::Ollama => "ollama",
                                    ExplainProvider::Gemini => "gemini",
                                    ExplainProvider::Copy => "copy",
                                }
                            >
                                <option value="ollama">"Ollama"</option>
                                <option value="gemini">"Gemini"</option>
                                <option value="copy">"Copy for Claude"</option>
                            </select>
                            <button
                                class="small explain-btn"
                                on:click=on_explain
                                disabled=move || nav.explanation.get() == ExplanationPane::Loading
                                title="Explain this function with the selected provider"
                            >
                                {explain_label}
                            </button>
                        </div>
                    </div>
                    {changed_hint}
                    <div
                        class=if linked { "code-block linked" } else { "code-block" }
                        title=if linked { "Click a line to show it in the editor" } else { "" }
                    >{rows}</div>
                    {explanation_view(nav)}
                </div>
            }
            .into_any()
        }
    }
}

fn explanation_view(nav: Nav) -> AnyView {
    match nav.explanation.get() {
        ExplanationPane::Idle => ().into_any(),
        ExplanationPane::Loading => {
            view! { <p class="hint code-status explain-status">"Generating explanation…"</p> }
                .into_any()
        }
        ExplanationPane::Error(msg) => {
            view! { <p class="hint warn code-status explain-status">{msg}</p> }.into_any()
        }
        ExplanationPane::Ready(text) => view! {
            <div class="explanation-pane">
                <h4>"Explanation"</h4>
                <pre class="explanation-text">{text}</pre>
            </div>
        }
        .into_any(),
    }
}

// ---------------------------------------------------------------------------
// Report cards
// ---------------------------------------------------------------------------

#[component]
fn Overview(summary: RwSignal<Option<Summary>>, vertical: RwSignal<String>) -> impl IntoView {
    move || {
        summary.get().map(|s| {
            let vertical = vertical.get();
            let vertical_row = (!vertical.is_empty())
                .then(|| view! { <li><span>"Vertical"</span><b>{vertical}</b></li> });
            view! {
                <div class="card">
                    <h3>"Overview"</h3>
                    <ul class="stats">
                        {vertical_row}
                        <li><span>"Files"</span><b>{s.files}</b></li>
                        <li><span>"Functions"</span><b>{s.nodes}</b></li>
                        <li><span>"Calls"</span><b>{s.edges}</b></li>
                        <li><span>"External"</span><b>{s.external_nodes}</b></li>
                        <li><span>"Diagnostics"</span><b>{s.diagnostics}</b></li>
                        <li><span>"Suggestions"</span><b>{s.suggestions}</b></li>
                    </ul>
                </div>
            }
        })
    }
}

#[component]
fn Suggestions(
    suggestions: RwSignal<Vec<Suggestion>>,
    diagnostics: RwSignal<Vec<Diagnostic>>,
    state: StateHandle,
    actions: ActionsHandle,
) -> impl IntoView {
    move || {
        let items = suggestions.get();
        let diags = diagnostics.get();
        (!items.is_empty()).then(|| {
            let rows = items
                .into_iter()
                .map(|s| {
                    let targets = s
                        .targets
                        .iter()
                        .map(|t| t.as_str())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let node_idx = s.node.map(|id| id.0 as usize);
                    let loc = node_idx.and_then(|idx| {
                        state.with_value(|st| {
                            st.borrow()
                                .graph
                                .as_ref()
                                .map(|g| compact_location(&short_location(g, NodeId(idx as u32))))
                        })
                    });
                    let related: Vec<(usize, String)> = if node_idx.is_none() && !s.codes.is_empty() {
                        diags
                            .iter()
                            .filter(|d| s.codes.iter().any(|c| c == &d.code))
                            .filter_map(|d| {
                                d.node.map(|id| {
                                    let idx = id.0 as usize;
                                    let label = state.with_value(|st| {
                                        st.borrow().graph.as_ref().map_or_else(
                                            || format!("node {}", idx),
                                            |g| compact_location(&short_location(g, id)),
                                        )
                                    });
                                    (idx, label)
                                })
                            })
                            .take(6)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let jump_idx = node_idx.or_else(|| related.first().map(|(i, _)| *i));
                    let jumpable = jump_idx.is_some();
                    let mut class = String::from("sugg");
                    if jumpable {
                        class.push_str(" sugg-jump");
                    }
                    let scope = if loc.is_some() {
                        loc.clone().unwrap_or_default()
                    } else if !related.is_empty() {
                        format!("{} location(s) — click to jump", related.len())
                    } else if s.node.is_none() && !s.codes.is_empty() {
                        "Project-wide — see Diagnostics".to_string()
                    } else if s.node.is_none() {
                        "Project-wide".to_string()
                    } else {
                        String::new()
                    };
                    let title = s.title.clone();
                    let rationale = s.rationale.clone();
                    let related_links: Vec<AnyView> = related
                        .into_iter()
                        .map(|(ridx, label)| {
                            view! {
                                <button
                                    type="button"
                                    class="sugg-related-link"
                                    on:click=move |ev: leptos::ev::MouseEvent| {
                                        ev.stop_propagation();
                                        actions.with_value(|a| a.go.clone())(ridx, true);
                                    }
                                >
                                    {label}
                                </button>
                            }
                            .into_any()
                        })
                        .collect();
                    view! {
                        <li
                            class=class
                            title=if jumpable { "Jump to node on canvas" } else { "" }
                            on:click=move |_| {
                                if let Some(idx) = jump_idx {
                                    actions.with_value(|a| a.go.clone())(idx, true);
                                }
                            }
                        >
                            <div class="sugg-head">
                                <span class="prio">{s.priority}</span>
                                <b>{title}</b>
                            </div>
                            {(!scope.is_empty()).then(|| view! {
                                <div class="sugg-loc">{scope}</div>
                            })}
                            {(!related_links.is_empty()).then(|| view! {
                                <div class="sugg-related">{related_links}</div>
                            })}
                            <div class="sugg-fix"><span class="fix-label">"Fix: "</span>{rationale}</div>
                            <div class="sugg-tgt">{targets}</div>
                        </li>
                    }
                })
                .collect::<Vec<_>>();
            view! {
                <div class="card">
                    <h3>"Suggestions"</h3>
                    <ul class="list">{rows}</ul>
                </div>
            }
        })
    }
}

#[component]
fn Diagnostics(
    diagnostics: RwSignal<Vec<Diagnostic>>,
    lens_filter: RwSignal<Option<String>>,
    actions: ActionsHandle,
    state: StateHandle,
) -> impl IntoView {
    move || {
        let items = diagnostics.get();
        (!items.is_empty()).then(|| {
            let lenses: Vec<String> = {
                let mut v: Vec<String> = items.iter().map(|d| d.lens.clone()).collect();
                v.sort();
                v.dedup();
                v
            };
            let active = lens_filter.get();
            let filtered: Vec<&Diagnostic> = items
                .iter()
                .filter(|d| active.as_ref().is_none_or(|l| &d.lens == l))
                .collect();
            let total = items.len();
            let shown = filtered.len();
            let lens_chips = lenses.len() > 1;
            let chips = lenses
                .into_iter()
                .map(|lens| {
                    let active_here = active.as_ref() == Some(&lens);
                    let class = if active_here {
                        "lens-chip on"
                    } else {
                        "lens-chip"
                    };
                    view! {
                        <button
                            type="button"
                            class=class
                            on:click=move |_| {
                                lens_filter.update(|f| {
                                    if f.as_ref() == Some(&lens) {
                                        *f = None;
                                    } else {
                                        *f = Some(lens.clone());
                                    }
                                });
                            }
                        >
                            {lens.clone()}
                        </button>
                    }
                })
                .collect::<Vec<_>>();
            let rows = filtered
                .iter()
                .take(14)
                .map(|d| {
                    let sev = d.severity.to_string();
                    let lens = d.lens.clone();
                    let node_idx = d.node.map(|id| id.0 as usize);
                    let jumpable = node_idx.is_some();
                    let loc = node_idx.and_then(|idx| {
                        state.with_value(|st| {
                            st.borrow()
                                .graph
                                .as_ref()
                                .map(|g| compact_location(&short_location(g, NodeId(idx as u32))))
                        })
                    });
                    let mut class = format!("diag sev-{sev}");
                    if jumpable {
                        class.push_str(" diag-jump");
                    }
                    view! {
                        <li
                            class=class
                            title=if jumpable { "Jump to node on canvas" } else { "" }
                            on:click=move |_| {
                                if let Some(idx) = node_idx {
                                    actions.with_value(|a| a.go.clone())(idx, true);
                                }
                            }
                        >
                            <span class="sev">{sev.clone()}</span>
                            <span class="lens-badge">{lens}</span>
                            {loc.map(|l| view! { <span class="diag-loc">{l}</span> })}
                            {d.message.clone()}
                        </li>
                    }
                })
                .collect::<Vec<_>>();
            view! {
                <div class="card diagnostics-card">
                    <h3>{format!("Diagnostics ({shown}/{total})")}</h3>
                    {lens_chips.then(|| view! { <div class="lens-filters">{chips}</div> })}
                    <ul class="list">{rows}</ul>
                </div>
            }
        })
    }
}

#[component]
fn Legend() -> impl IntoView {
    view! {
        <div class="card legend">
            <h3>"Legend"</h3>
            <ul>
                <li><i class="dot fn"></i>"function"</li>
                <li><i class="dot method"></i>"method"</li>
                <li><i class="dot closure"></i>"closure"</li>
                <li><i class="dot external"></i>"external / unresolved"</li>
                <li><i class="dot sel"></i>"selected · "<i class="dot anchor"></i>"flow source · "<i class="dot path"></i>"on path"</li>
            </ul>
            <p class="hint">"Size ∝ fan-in · warmer ∝ complexity"</p>
            <p class="hint">"Drag to pan · scroll to zoom · click a node"</p>
        </div>
    }
}

// ---------------------------------------------------------------------------
// Canvas plumbing
// ---------------------------------------------------------------------------

/// Create the viewer on first use, otherwise swap the scene; then draw. Care is
/// taken never to hold the `RefCell` borrow across the async device request.
async fn present_scene(state: &Shared) -> Result<Option<HtmlCanvasElement>, String> {
    let (need_viewer, canvas, scene) = {
        let s = state.borrow();
        (s.viewer.is_none(), s.canvas.clone(), s.scene.clone())
    };
    let Some(scene) = scene else {
        return Ok(None);
    };

    let mut swapped = None;
    if need_viewer {
        let canvas = canvas.ok_or_else(|| "canvas is not ready yet".to_string())?;
        resize_canvas(&canvas);
        let viewer = WebViewer::new(canvas.clone(), &scene).await?;
        // A WebGPU attempt that fails leaves its canvas unusable for the WebGL2
        // retry, so the viewer may have swapped in a replacement element. The
        // old node (and its listeners) is gone from the document; hand the new
        // one back so the caller can re-wire it.
        let used = viewer.canvas();
        if !canvas.is_same_node(Some(&used)) {
            resize_canvas(&used);
            swapped = Some(used.clone());
            state.borrow_mut().canvas = Some(used);
        }
        state.borrow_mut().viewer = Some(viewer);
    } else if let Some(viewer) = state.borrow_mut().viewer.as_mut() {
        viewer.set_scene(&scene);
    }

    if let Some(viewer) = state.borrow_mut().viewer.as_mut() {
        viewer.render();
    }
    Ok(swapped)
}

/// Scroll the right-hand pane back to the top (see `select_node`).
fn scroll_side_to_top() {
    if let Some(side) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".side, .node-dock").ok().flatten())
    {
        side.set_scroll_top(0);
    }
}

/// Once the Code tab has rendered a snippet, scroll it so the editor's cursor
/// line — else the start of the highlighted span — sits a third of the way
/// down (snippets can be the whole file). Deferred a tick: the rows are
/// rendered by the effect the snippet signal triggers.
fn scroll_code_to_highlight() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let scroll = Closure::once_into_js(|| {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let pane = doc.query_selector(".detail-code").ok().flatten();
        let first = doc
            .query_selector(".detail-code .code-line.cursor")
            .ok()
            .flatten()
            .or_else(|| {
                doc.query_selector(".detail-code .code-line.hl")
                    .ok()
                    .flatten()
            });
        if let (Some(pane), Some(first)) = (pane, first) {
            let offset =
                first.get_bounding_client_rect().top() - pane.get_bounding_client_rect().top();
            let target =
                f64::from(pane.scroll_top()) + offset - f64::from(pane.client_height()) / 3.0;
            pane.set_scroll_top(target.max(0.0) as i32);
        }
    });
    let _ =
        window.set_timeout_with_callback_and_timeout_and_arguments_0(scroll.unchecked_ref(), 30);
}

/// Match the canvas backing store to its CSS pixel size so mouse coordinates
/// and world coordinates stay 1:1 (keeps hit testing honest).
fn resize_canvas(canvas: &HtmlCanvasElement) {
    let w = canvas.client_width();
    let h = canvas.client_height();
    if w > 0 {
        canvas.set_width(w as u32);
    }
    if h > 0 {
        canvas.set_height(h as u32);
    }
}

fn wire_pointer_events(
    canvas: &HtmlCanvasElement,
    state: Shared,
    nav: Nav,
    labels: RwSignal<Vec<LabelBox>>,
) {
    // mousedown: begin a potential drag.
    {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |ev: MouseEvent| {
            let mut s = state.borrow_mut();
            let at = (ev.offset_x() as f64, ev.offset_y() as f64);
            s.press = Some(at);
            s.drag = Some(at);
            s.moved = false;
        }) as Box<dyn FnMut(MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback("mousedown", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // mousemove: pan while dragging.
    {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |ev: MouseEvent| {
            let panned = {
                let mut s = state.borrow_mut();
                if let Some((lx, ly)) = s.drag {
                    let x = ev.offset_x() as f64;
                    let y = ev.offset_y() as f64;
                    // Measured from the press, in CSS pixels (scale 1); see
                    // `lcw_render::interact::is_click`. Until the slop is
                    // exceeded nothing pans, so a click never nudges the view.
                    let (px, py) = s.press.unwrap_or((lx, ly));
                    let delta = if s.moved {
                        Some(((x - lx) as f32, (y - ly) as f32))
                    } else if !interact::is_click([px as f32, py as f32], [x as f32, y as f32], 1.0)
                    {
                        s.moved = true;
                        Some(((x - px) as f32, (y - py) as f32))
                    } else {
                        None
                    };
                    s.drag = Some((x, y));
                    match (delta, s.viewer.as_mut()) {
                        (Some((dx, dy)), Some(viewer)) => {
                            viewer.pan(dx, dy);
                            true
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            };
            if panned {
                refresh_view(&state, labels);
            }
        }) as Box<dyn FnMut(MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback("mousemove", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // mouseup: a click (no drag) selects the node under the cursor, or clears
    // the selection when the background is clicked.
    {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |ev: MouseEvent| {
            let pick = {
                let mut s = state.borrow_mut();
                let is_click = s.drag.is_some() && !s.moved;
                // Pick where the press landed: that is where the user aimed.
                let (x, y) = s
                    .press
                    .unwrap_or((ev.offset_x() as f64, ev.offset_y() as f64));
                s.drag = None;
                s.press = None;
                if !is_click {
                    return;
                }
                match (s.viewer.as_ref(), s.scene.as_ref()) {
                    (Some(viewer), Some(scene)) => {
                        let world = viewer.screen_to_world(x as f32, y as f32);
                        let slop = interact::pick_slop_world(viewer.camera().zoom, 1.0);
                        if let Some(idx) = interact::pick_node(scene, world, slop) {
                            Some(PickResult::Node(idx))
                        } else if s.boxes_on {
                            interact::pick_group(&s.groups, world).map(PickResult::Group)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            match pick {
                Some(PickResult::Node(idx)) => pick_node(&state, nav, labels, idx, false, true),
                Some(PickResult::Group(gi)) => focus_group(&state, labels, gi),
                // With a flow source set, a background click is almost always a
                // near miss on the target: keep the source and the selection.
                None if nav.anchor.get_untracked().is_some() => {}
                None => clear_selection(&state, nav, labels),
            }
        }) as Box<dyn FnMut(MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback("mouseup", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // wheel: zoom around the cursor.
    {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |ev: WheelEvent| {
            ev.prevent_default();
            let x = ev.offset_x() as f32;
            let y = ev.offset_y() as f32;
            let factor = if ev.delta_y() < 0.0 { 1.1 } else { 1.0 / 1.1 };
            {
                let mut s = state.borrow_mut();
                if let Some(viewer) = s.viewer.as_mut() {
                    viewer.zoom_at(x, y, factor);
                }
            }
            refresh_view(&state, labels);
        }) as Box<dyn FnMut(WheelEvent)>);
        let _ = canvas.add_event_listener_with_callback("wheel", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

/// Match canvas backing store to the stage after a layout change.
fn sync_canvas_layout(state: &Shared, labels: RwSignal<Vec<LabelBox>>) {
    {
        let mut s = state.borrow_mut();
        if let Some(canvas) = s.canvas.clone() {
            resize_canvas(&canvas);
            let (w, h) = (canvas.width(), canvas.height());
            if let Some(viewer) = s.viewer.as_mut() {
                viewer.resize(w, h);
            }
        }
    }
    refresh_view(state, labels);
}

/// Keep the canvas + camera in sync with window resizes.
fn wire_resize(state: Shared, labels: RwSignal<Vec<LabelBox>>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let cb = Closure::wrap(Box::new(move |_ev: web_sys::Event| {
        sync_canvas_layout(&state, labels);
    }) as Box<dyn FnMut(web_sys::Event)>);
    let _ = window.add_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
    cb.forget();
}

/// Render the viewer, then refresh the DOM label overlay and the minimap. This
/// is the single "the camera or scene changed" entry point, so labels and the
/// minimap viewport rectangle always track the main view.
fn refresh_view(state: &Shared, labels: RwSignal<Vec<LabelBox>>) {
    {
        let mut s = state.borrow_mut();
        if let Some(viewer) = s.viewer.as_mut() {
            viewer.render();
        }
    }
    let boxes = {
        let s = state.borrow();
        compute_label_boxes(&s)
    };
    labels.set(boxes);
    redraw_minimap(state);
}

/// Rebuild the display scene from the toggles (bundling / search / selection),
/// swap it into the viewer *without* moving the camera, then refresh overlays.
/// Frame the camera on one crate box (canvas click on the box background).
fn focus_group(state: &Shared, labels: RwSignal<Vec<LabelBox>>, index: usize) {
    let bounds = {
        let s = state.borrow();
        s.groups.get(index).map(|b| (b.min, b.max))
    };
    if let Some((min, max)) = bounds {
        if let Some(viewer) = state.borrow_mut().viewer.as_mut() {
            viewer.fit(min, max);
        }
    }
    refresh_view(state, labels);
}

fn rebuild_and_refresh(state: &Shared, labels: RwSignal<Vec<LabelBox>>) {
    let scene = {
        let s = state.borrow();
        s.compose_scene()
    };
    if let Some(scene) = scene {
        {
            let mut s = state.borrow_mut();
            if let Some(viewer) = s.viewer.as_mut() {
                viewer.replace_scene(&scene);
            }
            s.scene = Some(scene);
        }
        refresh_view(state, labels);
    }
}

/// Narrowest a crate box may be on screen and still get its name.
const GROUP_LABEL_MIN_PX: f32 = 48.0;

/// Project the crate names and the important nodes to screen space for the
/// DOM label overlay.
fn compute_label_boxes(s: &RenderState) -> Vec<LabelBox> {
    let (Some(viewer), Some(scene)) = (s.viewer.as_ref(), s.scene.as_ref()) else {
        return Vec::new();
    };
    let camera = viewer.camera();
    let mut out = Vec::new();
    if s.boxes_on {
        out.extend(
            group_labels(&s.groups, &camera, GROUP_LABEL_MIN_PX)
                .into_iter()
                .map(|l| {
                    let b = &s.groups[l.index];
                    let [r, g, bl] = group_color(b).map(|c| (c * 255.0) as u8);
                    let size = if b.external {
                        format!("{}", b.members)
                    } else {
                        format!("{} fn", b.members)
                    };
                    LabelBox {
                        text: format!("{} · {size}", b.name),
                        x: l.screen[0] as f64,
                        y: l.screen[1] as f64,
                        font: 12.0,
                        // Minus the label's 6px margin on each side (index.html).
                        group: Some((
                            format!("rgb({r},{g},{bl})"),
                            (l.width_px as f64 - 12.0).max(0.0),
                        )),
                    }
                }),
        );
    }
    if s.labels_on {
        out.extend(
            select_labels(&scene.nodes, &camera, &LabelOptions::default())
                .into_iter()
                .filter_map(|p| {
                    let (short, _qualified) = s.names.get(p.index)?;
                    let font = (9.0 + ((p.radius_px - 7.0) * 0.5) as f64).clamp(9.0, 15.0);
                    Some(LabelBox {
                        text: short.clone(),
                        x: p.screen[0] as f64,
                        y: p.screen[1] as f64,
                        font,
                        group: None,
                    })
                }),
        );
    }
    out
}

/// Draw the whole-graph overview (node dots + current viewport rectangle) on
/// the 2D minimap canvas.
fn redraw_minimap(state: &Shared) {
    let s = state.borrow();
    let (Some(canvas), Some(scene), Some(viewer)) =
        (s.minimap.as_ref(), s.scene.as_ref(), s.viewer.as_ref())
    else {
        return;
    };
    let ctx = match canvas.get_context("2d") {
        Ok(Some(obj)) => match obj.dyn_into::<CanvasRenderingContext2d>() {
            Ok(c) => c,
            Err(_) => return,
        },
        _ => return,
    };
    let w = canvas.width() as f64;
    let h = canvas.height() as f64;

    ctx.set_fill_style_str("rgba(9,12,18,0.92)");
    ctx.fill_rect(0.0, 0.0, w, h);
    ctx.set_stroke_style_str("#2a323d");
    ctx.set_line_width(1.0);
    ctx.stroke_rect(0.5, 0.5, w - 1.0, h - 1.0);

    let view = MinimapView::new(scene.min, scene.max, [w as f32, h as f32], MINIMAP_PADDING);
    for node in &scene.nodes {
        let p = view.world_to_minimap(node.center);
        let a = node.color[3].clamp(0.0, 1.0);
        let col = format!(
            "rgba({},{},{},{:.3})",
            (node.color[0] * 255.0) as u8,
            (node.color[1] * 255.0) as u8,
            (node.color[2] * 255.0) as u8,
            a
        );
        ctx.set_fill_style_str(&col);
        let r = (node.radius * view.scale()).clamp(0.6, 3.0) as f64;
        ctx.begin_path();
        let _ = ctx.arc(p[0] as f64, p[1] as f64, r, 0.0, std::f64::consts::TAU);
        ctx.fill();
    }

    let rect = view.viewport_rect(&viewer.camera());
    ctx.set_stroke_style_str("#4c8cf2");
    ctx.set_line_width(1.5);
    ctx.stroke_rect(rect.x as f64, rect.y as f64, rect.w as f64, rect.h as f64);
}

/// Wire minimap click/drag to recenter the camera on the clicked world point.
fn wire_minimap(canvas: &HtmlCanvasElement, state: Shared, labels: RwSignal<Vec<LabelBox>>) {
    fn recenter(state: &Shared, labels: RwSignal<Vec<LabelBox>>, x: f32, y: f32) {
        let world = {
            let s = state.borrow();
            let (Some(canvas), Some(scene)) = (s.minimap.as_ref(), s.scene.as_ref()) else {
                return;
            };
            let w = canvas.width() as f32;
            let h = canvas.height() as f32;
            let view = MinimapView::new(scene.min, scene.max, [w, h], MINIMAP_PADDING);
            view.minimap_to_world([x, y])
        };
        {
            let mut s = state.borrow_mut();
            if let Some(viewer) = s.viewer.as_mut() {
                viewer.center_on(world[0], world[1]);
            }
        }
        refresh_view(state, labels);
    }

    // mousedown: start recenter drag and jump immediately.
    {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |ev: MouseEvent| {
            state.borrow_mut().mm_drag = true;
            recenter(&state, labels, ev.offset_x() as f32, ev.offset_y() as f32);
        }) as Box<dyn FnMut(MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback("mousedown", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // mousemove: keep recentering while the button is held.
    {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |ev: MouseEvent| {
            let dragging = state.borrow().mm_drag;
            if dragging {
                recenter(&state, labels, ev.offset_x() as f32, ev.offset_y() as f32);
            }
        }) as Box<dyn FnMut(MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback("mousemove", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // mouseup / mouseleave: end the drag.
    for evname in ["mouseup", "mouseleave"] {
        let state = state.clone();
        let cb = Closure::wrap(Box::new(move |_ev: MouseEvent| {
            state.borrow_mut().mm_drag = false;
        }) as Box<dyn FnMut(MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback(evname, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn target_value(ev: &web_sys::Event) -> String {
    ev.target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        .map(|el| el.value())
        .unwrap_or_default()
}

fn target_checked(ev: &web_sys::Event) -> bool {
    ev.target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        .map(|el| el.checked())
        .unwrap_or(false)
}
