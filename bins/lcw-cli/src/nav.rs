//! Text renderers for the CLI-only views (`outline`, `entries`, `cfg`, `api`,
//! `search`, lookup errors). Pure functions over `lcw-query` results, so they
//! are unit-tested without running the engine. The renderers `lcw-mcp` also
//! needs (`explain`, `calls`, `walk`, `impact`) and the JSON views live in
//! `lcw-agent`.

use std::fmt::Write as _;

use lcw_agent::text::location;
pub use lcw_agent::text::{format_call_tree, format_card, format_impact, format_walk};
use lcw_core::{display_path, CodeGraph, NodeId};
use lcw_query::{EntryKind, EntryPoint, Lookup, Outline, OutlineNode};

// ---------------------------------------------------------------------------
// outline
// ---------------------------------------------------------------------------

/// How much of the outline to print.
#[derive(Debug, Clone, Copy, Default)]
pub struct OutlineStyle {
    /// Collapse scopes at this depth (0 = crates) into a one-line summary.
    pub max_depth: Option<u32>,
    /// Print only scopes (with function counts), never individual functions.
    pub scopes_only: bool,
}

fn entry_marker(entry: Option<EntryKind>) -> &'static str {
    match entry {
        Some(EntryKind::Main) => "  ★ main",
        Some(EntryKind::Exported) => "  ⇥ export",
        Some(EntryKind::PublicRoot) => "  ◇ pub root",
        Some(EntryKind::Root) => "  ○ root",
        Some(EntryKind::Test) => "  ⚑ test",
        None => "",
    }
}

/// Render the outline as a box-drawing tree.
pub fn format_outline(outline: &Outline, graph: &CodeGraph, style: &OutlineStyle) -> String {
    let mut out = format!(
        "outline: {} function(s) in {} scope(s)\n",
        outline.functions, outline.scopes
    );
    let n = outline.roots.len();
    for (i, root) in outline.roots.iter().enumerate() {
        write_outline_node(&mut out, root, graph, "", i + 1 == n, style);
    }
    out
}

fn write_outline_node(
    out: &mut String,
    node: &OutlineNode,
    graph: &CodeGraph,
    prefix: &str,
    last: bool,
    style: &OutlineStyle,
) {
    let connector = if last { "└── " } else { "├── " };
    let child_prefix = format!("{prefix}{}", if last { "    " } else { "│   " });

    if node.is_scope() {
        let collapsed = style.max_depth.is_some_and(|d| node.depth >= d);
        let entries = if node.entries > 0 {
            format!(
                ", {} entr{}",
                node.entries,
                if node.entries == 1 { "y" } else { "ies" }
            )
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "{prefix}{connector}{}/  ({} fn{entries}){}",
            node.label,
            node.functions,
            if collapsed { "  …" } else { "" }
        );
        if collapsed {
            return;
        }
        let shown: Vec<&OutlineNode> = node
            .children
            .iter()
            .filter(|c| !style.scopes_only || c.is_scope())
            .collect();
        let n = shown.len();
        for (i, c) in shown.into_iter().enumerate() {
            write_outline_node(out, c, graph, &child_prefix, i + 1 == n, style);
        }
    } else if let Some(id) = node.node {
        let _ = writeln!(
            out,
            "{prefix}{connector}{}  cc {} · in {} · out {}{}   {}",
            node.label,
            node.cyclomatic,
            graph.in_degree(id),
            graph.out_degree(id),
            entry_marker(node.entry),
            location(graph, id)
        );
    }
}

// ---------------------------------------------------------------------------
// entries
// ---------------------------------------------------------------------------

/// Render a function's control flow as a numbered list of boxes, each with
/// its lines, label, calls and where its arrows go.
pub fn format_cfg(graph: &CodeGraph, id: NodeId, cf: &lcw_core::ControlFlow) -> String {
    use lcw_core::{CfgEdgeKind as E, CfgNodeKind as K};
    let mut out = String::new();
    let trunc = if cf.truncated {
        " (cut at 200 boxes)"
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "{}  lines {}-{} · {} boxes{trunc}",
        graph.node(id).qualified_name,
        cf.start_line,
        cf.end_line,
        cf.nodes.len()
    );
    for n in &cf.nodes {
        let kind = match n.kind {
            K::Entry => "entry",
            K::Exit => "exit",
            K::Block => "block",
            K::Branch => "branch",
            K::Loop => "loop",
            K::Return => "return",
            K::Panic => "panic",
        };
        let lines = if n.start_line == n.end_line {
            format!("L{}", n.start_line)
        } else {
            format!("L{}-{}", n.start_line, n.end_line)
        };
        let arrows: Vec<String> = cf
            .edges
            .iter()
            .filter(|e| e.from == n.id)
            .map(|e| {
                let k = match e.kind {
                    E::Next => String::new(),
                    E::True => "true ".into(),
                    E::False => "false ".into(),
                    E::Arm => format!("{} ", e.label.as_deref().unwrap_or("arm")),
                    E::Back => "back ".into(),
                    E::Break => "break ".into(),
                    E::Continue => "continue ".into(),
                    E::Error => "? ".into(),
                };
                format!("{k}#{}", e.to)
            })
            .collect();
        let _ = writeln!(out, "  #{:<3} {kind:<7} {lines:<10} {}", n.id, n.label);
        if !n.calls.is_empty() {
            let _ = writeln!(out, "        calls: {}", n.calls.join(", "));
        }
        if !arrows.is_empty() {
            let _ = writeln!(out, "        -> {}", arrows.join(", "));
        }
    }
    out
}

/// Render a module's public API: one line per name with its kind, where it
/// lives, how many functions are behind it and the `pub use` that exposes it.
pub fn format_api(graph: &CodeGraph, api: &lcw_query::PublicApi, limit: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}: {} public names", api.module, api.items.len());
    for i in api.items.iter().take(limit) {
        let fns = match i.kind {
            lcw_query::ApiKind::Item => String::new(),
            _ => format!(" ({} fn)", i.functions),
        };
        let via = i
            .via
            .and_then(|s| graph.file_path(s.file()).map(|p| (p, s.start_line)))
            .map(|(p, l)| format!("   via {}:{l}", display_path(p)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  {:<8} {:<24} {}{fns}{via}",
            i.kind.as_str(),
            i.name,
            i.path
        );
    }
    if api.items.len() > limit {
        let _ = writeln!(out, "  ... +{} more", api.items.len() - limit);
    }
    out
}

/// Render entry points grouped by kind. `reach[i]`, when present, is the
/// number of internal functions reachable from `entries[i]`.
pub fn format_entries(
    graph: &CodeGraph,
    entries: &[EntryPoint],
    reach: &[Option<usize>],
) -> String {
    let mut out = String::new();
    if entries.is_empty() {
        out.push_str("no entry points found\n");
        return out;
    }
    let mut current: Option<EntryKind> = None;
    for (i, e) in entries.iter().enumerate() {
        if current != Some(e.kind) {
            current = Some(e.kind);
            let count = entries.iter().filter(|x| x.kind == e.kind).count();
            let title = match e.kind {
                EntryKind::Main => "main — where the program starts",
                EntryKind::Exported => {
                    "exported — called from outside this code: bootloader, hardware, WASM host, FFI"
                }
                EntryKind::PublicRoot => "public roots — API surface nobody calls internally",
                EntryKind::Root => "private roots — uncalled: dynamic dispatch or dead code",
                EntryKind::Test => "tests — roots for the test harness",
            };
            let _ = writeln!(out, "{}{title} ({count})", if i > 0 { "\n" } else { "" });
        }
        let reach_str = match reach.get(i).copied().flatten() {
            Some(r) => format!("   reaches {r} fn"),
            None => String::new(),
        };
        let _ = writeln!(
            out,
            "  {}   [{}]{}",
            graph.node(e.id).qualified_name,
            location(graph, e.id),
            reach_str
        );
    }
    out
}

// ---------------------------------------------------------------------------
// lookup errors and search
// ---------------------------------------------------------------------------

/// The text shown when a symbol is ambiguous or unknown: the candidates, each
/// with its location, so the next command can use a qualified name.
pub fn format_lookup_error(graph: &CodeGraph, query: &str, lookup: &Lookup) -> String {
    let (head, ids) = match lookup {
        Lookup::Found(_) => return String::new(),
        Lookup::Ambiguous(ids) => (
            format!("{query:?} is ambiguous; candidates (pass a qualified name):"),
            ids,
        ),
        Lookup::NotFound(ids) if ids.is_empty() => {
            return format!("no symbol matches {query:?}\n");
        }
        Lookup::NotFound(ids) => (format!("no symbol matches {query:?}; did you mean:"), ids),
    };
    let mut out = format!("{head}\n");
    for &id in ids {
        let _ = writeln!(
            out,
            "  {}   [{}]",
            graph.node(id).qualified_name,
            location(graph, id)
        );
    }
    out
}

/// Text view of `lcw_agent::json::search` output.
pub fn format_search(v: &serde_json::Value) -> String {
    let mut out = String::new();
    let matches = v["matches"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if matches.is_empty() {
        let _ = writeln!(out, "no symbol matches {}", v["query"]);
        return out;
    }
    if v.get("fuzzy").is_some() {
        let _ = writeln!(out, "no symbol contains {}; closest names:", v["query"]);
    }
    for m in matches {
        let _ = writeln!(
            out,
            "  {}   [{}]",
            m["qualified_name"].as_str().unwrap_or(""),
            m["at"].as_str().unwrap_or("")
        );
    }
    if let Some(n) = v.get("matches_more") {
        let _ = writeln!(out, "  ... +{n} more");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{Edge, EdgeKind, Node, NodeFlags, NodeKind, NodeStats, SourceSpan};
    use lcw_query::{call_tree, entry_points, outline, CallTreeOptions, Direction};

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
    fn outline_tree_has_scopes_functions_and_markers() {
        let g = graph();
        let text = format_outline(&outline(&g), &g, &OutlineStyle::default());
        assert!(text.starts_with("outline: 3 function(s) in 2 scope(s)"));
        assert!(text.contains("└── app/  (3 fn, 1 entry)"));
        assert!(text.contains("    ├── core/  (2 fn)"));
        assert!(text.contains("    │   ├── run  cc 1 · in 1 · out 1   src/lib.rs:10"));
        assert!(text.contains("    └── main  cc 1 · in 0 · out 1  ★ main   src/lib.rs:1"));

        let collapsed = format_outline(
            &outline(&g),
            &g,
            &OutlineStyle {
                max_depth: Some(1),
                scopes_only: false,
            },
        );
        assert!(collapsed.contains("core/  (2 fn)  …"));
        assert!(!collapsed.contains("run  cc"));
    }

    #[test]
    fn entries_and_call_tree_render() {
        let g = graph();
        let entries = entry_points(&g);
        let text = format_entries(&g, &entries, &[Some(2)]);
        assert!(text.contains("main — where the program starts (1)"));
        assert!(text.contains("  app::main   [src/lib.rs:1]   reaches 2 fn"));

        let main = g.node_by_qualified("app::main").unwrap();
        let tree = call_tree(&g, main, &CallTreeOptions::default());
        let text = format_call_tree(&g, &tree, Direction::Callees);
        assert!(text.starts_with("calls from app::main"));
        assert!(text.contains("└── → app::core::run"));
        assert!(text.contains("    └── → app::core::step"));

        let step = g.node_by_qualified("app::core::step").unwrap();
        let up = CallTreeOptions {
            direction: Direction::Callers,
            ..Default::default()
        };
        let text = format_call_tree(&g, &call_tree(&g, step, &up), Direction::Callers);
        assert!(text.contains("← app::core::run   [src/lib.rs:10]  calls @ src/lib.rs:11, 12"));
    }

    #[test]
    fn impact_and_lookup_errors_render() {
        let mut g = graph();
        let step = g.node_by_qualified("app::core::step").unwrap();
        let imp = lcw_query::impact(&g, step, 3).unwrap();
        let text = format_impact(&g, &imp, 10);
        assert!(text.starts_with("impact of app::core::step   [src/lib.rs:20]"));
        assert!(text.contains("2 caller(s) in 1 file(s) within depth 3: d1 1 · d2 1"));
        assert!(text.contains("main     app::main   [src/lib.rs:1]"));
        assert!(text.contains("[2] app::main   [src/lib.rs:1]  calls run @ src/lib.rs:2"));
        assert!(format_impact(&g, &imp, 1).contains("... +1 more"));

        def(&mut g, "app::other::run", 40, false);
        let l = lcw_query::lookup(&g, "run", 8);
        let text = format_lookup_error(&g, "run", &l);
        assert!(text.starts_with("\"run\" is ambiguous"));
        assert!(text.contains("  app::other::run   [src/lib.rs:40]"));
        let l = lcw_query::lookup(&g, "zzzz", 8);
        assert_eq!(
            format_lookup_error(&g, "zzzz", &l),
            "no symbol matches \"zzzz\"\n"
        );
    }
}
