//! Text renderers for `explain`, `calls`/`callers`, `walk` and `impact`,
//! shared by `lcw` and `lcw-mcp` so an agent reads the same text from either.
//! Pure functions over `lcw-query` results; the JSON views are in [`crate::json`].

use std::fmt::Write as _;

use lcw_core::{display_path, CodeGraph, NodeId, NodeKind};
use lcw_query::{
    edge_kind_str, kind_str, CallRef, CallTreeNode, Direction, EntryKind, Impact, NodeCard,
    Walkthrough,
};

/// `file:line` for a node, or `<external>`.
pub fn location(graph: &CodeGraph, id: NodeId) -> String {
    let n = graph.node(id);
    match graph.file_path(n.span.file()) {
        Some(p) if n.kind != NodeKind::External => {
            format!("{}:{}", display_path(p), n.span.start_line)
        }
        _ => "<external>".to_string(),
    }
}

fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Call sites as `file:263, 269, 271` (a new `; file:` per file), or `None`
/// when no site has a known file. A line holding several calls lists each as
/// `line:col` (1-based column), e.g. `file:12:5, 12:18`. `short` prints base
/// names only. `sites` must be sorted, as [`lcw_query::call_sites`] returns.
fn site_list(graph: &CodeGraph, sites: &[lcw_core::SourceSpan], short: bool) -> Option<String> {
    let sites: Vec<_> = sites.iter().filter(|s| s.start_line > 0).collect();
    let same_line = |a: &lcw_core::SourceSpan, b: &lcw_core::SourceSpan| {
        a.file() == b.file() && a.start_line == b.start_line
    };
    let mut out = String::new();
    let mut file = None;
    for (i, s) in sites.iter().enumerate() {
        let Some(p) = graph.file_path(s.file()) else {
            continue;
        };
        let shared = (i > 0 && same_line(sites[i - 1], s))
            || sites.get(i + 1).is_some_and(|n| same_line(n, s));
        let pos = if shared {
            format!("{}:{}", s.start_line, s.start_col + 1)
        } else {
            s.start_line.to_string()
        };
        if file == Some(s.file()) {
            let _ = write!(out, ", {pos}");
            continue;
        }
        let shown = display_path(p);
        let shown = if short { base_name(&shown) } else { &shown };
        let sep = if file.is_some() { "; " } else { "" };
        let _ = write!(out, "{sep}{shown}:{pos}");
        file = Some(s.file());
    }
    (!out.is_empty()).then_some(out)
}

// ---------------------------------------------------------------------------
// explain
// ---------------------------------------------------------------------------

/// `[direct x2 @ main.rs:32, 40]` — the edge behind a caller/callee line.
fn call_tag(graph: &CodeGraph, c: &CallRef) -> String {
    let mut s = format!("[{}", edge_kind_str(c.kind));
    if c.count > 1 {
        let _ = write!(s, " x{}", c.count);
    }
    if let Some(list) = site_list(graph, &c.sites, true) {
        let _ = write!(s, " @ {list}");
    } else if !c.site_file.is_empty() {
        let _ = write!(
            s,
            " @ {}:{}",
            base_name(&c.site_file),
            c.call_site.start_line
        );
    }
    s.push(']');
    s
}

/// The `explain` text view of a node card.
pub fn format_card(graph: &CodeGraph, card: &NodeCard, limit: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", card.qualified_name);
    let _ = writeln!(out, "  kind:    {}", kind_str(card.kind));
    let _ = writeln!(out, "  where:   {}", card.location());
    if let Some(entry) = card.entry {
        let _ = writeln!(out, "  entry:   {entry}");
    }
    let m = &card.metrics;
    let _ = writeln!(
        out,
        "  metrics: cc {}  params {}  loc {}  nesting {}  allocs {}",
        m.cyclomatic, m.parameters, m.lines_of_code, m.max_nesting, m.allocations
    );
    if !card.flags.is_empty() {
        let _ = writeln!(out, "  flags:   {}", card.flags.join(" "));
    }

    let _ = writeln!(out, "\n  inputs — {} caller(s):", card.inputs.len());
    for c in card.inputs.iter().take(limit) {
        let _ = writeln!(out, "    <- {}   {}", c.qualified_name, call_tag(graph, c));
    }
    if card.inputs.len() > limit {
        let _ = writeln!(out, "    ... +{} more", card.inputs.len() - limit);
    }

    let _ = writeln!(out, "\n  outputs — {} callee(s):", card.outputs.len());
    for c in card.outputs.iter().take(limit) {
        let ext = if c.external { "  (external)" } else { "" };
        let _ = writeln!(
            out,
            "    -> {}{}   {}",
            c.qualified_name,
            ext,
            call_tag(graph, c)
        );
    }
    if card.outputs.len() > limit {
        let _ = writeln!(out, "    ... +{} more", card.outputs.len() - limit);
    }
    out
}

// ---------------------------------------------------------------------------
// calls
// ---------------------------------------------------------------------------

/// Render a bounded call tree.
pub fn format_call_tree(graph: &CodeGraph, tree: &CallTreeNode, dir: Direction) -> String {
    let root = graph.node(tree.id);
    let mut out = match dir {
        Direction::Callees => format!(
            "calls from {}   [{}]\n",
            root.qualified_name,
            location(graph, tree.id)
        ),
        Direction::Callers => format!(
            "callers of {}   [{}]\n",
            root.qualified_name,
            location(graph, tree.id)
        ),
    };
    let n = tree.children.len() + usize::from(tree.truncated > 0);
    for (i, c) in tree.children.iter().enumerate() {
        write_call_node(&mut out, graph, c, "", i + 1 == n, dir);
    }
    if tree.truncated > 0 {
        let _ = writeln!(out, "└── … +{} more", tree.truncated);
    }
    out
}

/// `  calls @ file:263, 269` for a caller-tree row: every line where the
/// caller makes the call.
fn caller_site(graph: &CodeGraph, node: &CallTreeNode, dir: Direction) -> String {
    if dir != Direction::Callers {
        return String::new();
    }
    site_list(graph, &node.sites, false)
        .map(|l| format!("  calls @ {l}"))
        .unwrap_or_default()
}

fn write_call_node(
    out: &mut String,
    graph: &CodeGraph,
    node: &CallTreeNode,
    prefix: &str,
    last: bool,
    dir: Direction,
) {
    let connector = if last { "└── " } else { "├── " };
    let arrow = match dir {
        Direction::Callees => "→",
        Direction::Callers => "←",
    };
    let n = graph.node(node.id);
    let ext = if n.kind == NodeKind::External {
        "  (external)"
    } else {
        ""
    };
    let repeat = if node.repeat { "  ↺" } else { "" };
    let _ = writeln!(
        out,
        "{prefix}{connector}{arrow} {}{ext}{repeat}   [{}]{}",
        n.qualified_name,
        location(graph, node.id),
        caller_site(graph, node, dir)
    );
    let child_prefix = format!("{prefix}{}", if last { "    " } else { "│   " });
    let count = node.children.len() + usize::from(node.truncated > 0);
    for (i, c) in node.children.iter().enumerate() {
        write_call_node(out, graph, c, &child_prefix, i + 1 == count, dir);
    }
    if node.truncated > 0 {
        let _ = writeln!(out, "{child_prefix}└── … +{} more", node.truncated);
    }
}

// ---------------------------------------------------------------------------
// walk
// ---------------------------------------------------------------------------

/// The `walk` text view: one numbered line per step (at most `limit`),
/// indented by depth, as `N. name  def  @ call site`, with the calls folded
/// into it on the next line.
pub fn format_walk(graph: &CodeGraph, w: &Walkthrough, limit: usize) -> String {
    let mut out = format!(
        "walk from {}   [{}]  {} step(s)\n",
        graph.node(w.root).qualified_name,
        location(graph, w.root),
        w.steps.len()
    );
    for (i, st) in w.steps.iter().enumerate().take(limit) {
        let pad = "  ".repeat(st.depth as usize + 1);
        let via = st
            .via
            .and_then(|v| site_list(graph, &[v], true))
            .map(|s| format!("  @ {s}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{pad}{}. {}   [{}]{via}",
            i + 1,
            graph.node(st.id).qualified_name,
            location(graph, st.id)
        );
        if !st.folded.is_empty() || st.folded_external > 0 {
            let names: Vec<&str> = st
                .folded
                .iter()
                .map(|&f| graph.node(f).name.as_str())
                .collect();
            let ext = match st.folded_external {
                0 => String::new(),
                n if names.is_empty() => format!("{n} external"),
                n => format!(" (+{n} external)"),
            };
            let _ = writeln!(out, "{pad}   also calls: {}{ext}", names.join(", "));
        }
    }
    let more = w.steps.len().saturating_sub(limit) + w.cut;
    if more > 0 {
        let _ = writeln!(
            out,
            "  ... +{more} more step(s) (raise --max-steps or --depth)"
        );
    }
    out
}

// ---------------------------------------------------------------------------
// impact
// ---------------------------------------------------------------------------

fn sites_of(graph: &CodeGraph, c: &lcw_query::ImpactCaller) -> String {
    site_list(graph, &c.sites, false).unwrap_or_else(|| "?".to_string())
}

/// The `impact` text view: summary line, entry points reached, then every
/// caller (`limit` per list) as `[depth] name  def  calls via @ site`.
pub fn format_impact(graph: &CodeGraph, imp: &Impact, limit: usize) -> String {
    let root = graph.node(imp.root);
    let mut out = format!(
        "impact of {}   [{}]\n",
        root.qualified_name,
        location(graph, imp.root)
    );
    let hist = imp
        .by_depth
        .iter()
        .enumerate()
        .map(|(i, n)| format!("d{} {n}", i + 1))
        .collect::<Vec<_>>()
        .join(" · ");
    let _ = writeln!(
        out,
        "  {} caller(s) in {} file(s) within depth {}{}{}",
        imp.callers.len(),
        imp.files,
        imp.max_depth,
        if hist.is_empty() {
            String::new()
        } else {
            format!(": {hist}")
        },
        if imp.beyond_depth {
            "  (more beyond this depth)"
        } else {
            ""
        }
    );

    let entries: Vec<_> = imp.entry_points().collect();
    if !entries.is_empty() {
        let _ = writeln!(out, "\n  entry points reached ({}):", entries.len());
        for c in entries.iter().take(limit) {
            let kind = c.entry.map(EntryKind::as_str).unwrap_or("");
            let _ = writeln!(
                out,
                "    {kind:<8} {}   [{}]",
                graph.node(c.id).qualified_name,
                location(graph, c.id)
            );
        }
        if entries.len() > limit {
            let _ = writeln!(out, "    ... +{} more", entries.len() - limit);
        }
    }

    if !imp.callers.is_empty() {
        let _ = writeln!(out, "\n  callers:");
    }
    for c in imp.callers.iter().take(limit) {
        let _ = writeln!(
            out,
            "    [{}] {}   [{}]  calls {} @ {}",
            c.depth,
            graph.node(c.id).qualified_name,
            location(graph, c.id),
            graph.node(c.via).name,
            sites_of(graph, c)
        );
    }
    if imp.callers.len() > limit {
        let _ = writeln!(out, "    ... +{} more", imp.callers.len() - limit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{Edge, EdgeKind, Node, NodeFlags, NodeStats, SourceSpan};
    use lcw_query::node_card;

    // Same three-function fixture as `lcw-cli`'s `nav` tests. It is repeated
    // because a test-only helper cannot cross a crate boundary without
    // becoming part of the public API.
    fn def(g: &mut CodeGraph, qn: &str, line: u32, is_pub: bool) -> NodeId {
        let f = g.intern_file("src/lib.rs");
        g.add_node(Node {
            id: NodeId(0),
            name: qn.rsplit("::").next().unwrap().to_string(),
            qualified_name: qn.to_string(),
            module_path: qn.rsplit_once("::").map(|(m, _)| m.to_string()).unwrap(),
            kind: NodeKind::Function,
            span: SourceSpan::new(f, line, 0, line + 2, 1),
            flags: NodeFlags {
                is_pub,
                ..Default::default()
            },
            stats: NodeStats::default(),
        })
    }

    fn graph() -> CodeGraph {
        let mut g = CodeGraph::new();
        let main = def(&mut g, "app::main", 1, false);
        let run = def(&mut g, "app::core::run", 10, true);
        let step = def(&mut g, "app::core::step", 20, false);
        let f = g.intern_file("src/lib.rs");
        let edge = |l| Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, l, 0, l, 5));
        g.add_edge(main, run, edge(2));
        g.add_edge(run, step, edge(11));
        g.add_edge(run, step, edge(12));
        g
    }

    #[test]
    fn walk_text_numbers_steps_with_sites_and_folds() {
        let mut g = graph();
        let main = g.node_by_qualified("app::main").unwrap();
        let run = g.node_by_qualified("app::core::run").unwrap();
        g.node_mut(run).stats.lines_of_code = 10;
        let f = g.intern_file("src/lib.rs");
        let drop_fn = g.add_node(Node::external("std::mem::drop"));
        g.add_edge(
            run,
            drop_fn,
            Edge::new(EdgeKind::Unresolved, SourceSpan::new(f, 13, 0, 13, 2)),
        );
        let w = lcw_query::walkthrough(&g, main, &lcw_query::WalkOptions::default()).unwrap();
        let text = format_walk(&g, &w, 10);
        assert!(text.starts_with("walk from app::main   [src/lib.rs:1]  2 step(s)\n"));
        assert!(text.contains("  1. app::main   [src/lib.rs:1]\n"));
        assert!(text.contains("    2. app::core::run   [src/lib.rs:10]  @ lib.rs:2\n"));
        assert!(text.contains("       also calls: step (+1 external)\n"));
        assert!(!text.contains("more step"));
        assert!(format_walk(&g, &w, 1).contains("... +1 more step(s)"));
    }

    #[test]
    fn card_text_shows_edges_with_kind_and_site() {
        let g = graph();
        let step = g.node_by_qualified("app::core::step").unwrap();
        let text = format_card(&g, &node_card(&g, step).unwrap(), 20);
        assert!(text.starts_with("app::core::step\n"));
        assert!(text.contains("where:   src/lib.rs:20"));
        assert!(text.contains("<- app::core::run   [direct x2 @ lib.rs:11, 12]"));
        assert!(text.contains("outputs — 0 callee(s)"));
    }

    #[test]
    fn calls_sharing_a_line_show_their_columns() {
        let mut g = graph();
        let run = g.node_by_qualified("app::core::run").unwrap();
        let step = g.node_by_qualified("app::core::step").unwrap();
        let f = g.intern_file("src/lib.rs");
        g.add_edge(
            run,
            step,
            Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, 12, 17, 12, 22)),
        );
        let text = format_card(&g, &node_card(&g, step).unwrap(), 20);
        assert!(text.contains("<- app::core::run   [direct x3 @ lib.rs:11, 12:1, 12:18]"));
    }
}
