//! A guided walkthrough: the route through the code that runs from one entry,
//! as an ordered list of steps a reader can follow one at a time
//! (ADR 0005, `docs/decisions/0005-guided-walkthrough.md`).
//!
//! The route is the entry's callee tree ([`call_tree`]) read in preorder, so
//! steps come in the order the code runs them (first call site first) and
//! each function is a step once, where it is first met. What would only add
//! noise is folded into the step that calls it instead of becoming a step:
//! external calls, repeats of an earlier step, and trivial leaves (short
//! functions that call nothing internal: getters, constructors).

use lcw_core::{CodeGraph, NodeId, NodeKind, SourceSpan};
use serde::{Deserialize, Serialize};

use crate::reach::{call_tree, CallTreeNode, CallTreeOptions, Direction};

/// Knobs for [`walkthrough`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkOptions {
    /// Most steps returned, the root included; the rest are counted in
    /// [`Walkthrough::cut`]. At least 1 step (the root) is always returned.
    pub max_steps: usize,
    /// Call levels below the root to follow.
    pub max_depth: u32,
    /// A leaf with at most this many lines of code is folded, not a step.
    pub trivial_loc: u32,
}

impl Default for WalkOptions {
    fn default() -> Self {
        WalkOptions {
            max_steps: 40,
            max_depth: 6,
            trivial_loc: 3,
        }
    }
}

/// One stop on the route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkStep {
    pub id: NodeId,
    /// Call levels below the root (the root is 0).
    pub depth: u32,
    /// Index in [`Walkthrough::steps`] of the step that calls this one;
    /// `None` for the root.
    pub parent: Option<usize>,
    /// Where the parent calls this step (in the parent's file); `None` for
    /// the root.
    pub via: Option<SourceSpan>,
    /// Internal calls made here that are not steps: earlier steps and
    /// trivial leaves, in call-site order.
    pub folded: Vec<NodeId>,
    /// External calls made here (std, other crates): counted, not listed,
    /// because naming `map` and `Ok` on every step buries the route.
    pub folded_external: usize,
}

/// The route from [`Walkthrough::root`], in reading order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Walkthrough {
    pub root: NodeId,
    /// Never empty: `steps[0]` is the root.
    pub steps: Vec<WalkStep>,
    /// Steps left out by [`WalkOptions::max_steps`].
    pub cut: usize,
}

/// The walkthrough from `root`.
///
/// Returns `None` when `root` is not in `graph` or is an external node (there
/// is no code to walk). Deterministic: the same graph, root and options always
/// give the same steps. `O(n + e)` over the nodes within `max_depth`.
pub fn walkthrough(graph: &CodeGraph, root: NodeId, opts: &WalkOptions) -> Option<Walkthrough> {
    if graph.try_node(root)?.kind == NodeKind::External {
        return None;
    }
    let tree = call_tree(
        graph,
        root,
        &CallTreeOptions {
            direction: Direction::Callees,
            max_depth: opts.max_depth,
            max_children: usize::MAX,
            include_external: true,
        },
    );
    let mut walk = Walkthrough {
        root,
        steps: vec![WalkStep {
            id: root,
            depth: 0,
            parent: None,
            via: None,
            folded: Vec::new(),
            folded_external: 0,
        }],
        cut: 0,
    };
    visit(graph, &tree, 0, opts, &mut walk);
    Some(walk)
}

/// Add `node`'s children under the step at `at`, depth-first.
fn visit(
    graph: &CodeGraph,
    node: &CallTreeNode,
    at: usize,
    opts: &WalkOptions,
    walk: &mut Walkthrough,
) {
    for child in &node.children {
        match fate(graph, child, opts) {
            Fate::External => {
                walk.steps[at].folded_external += 1;
                continue;
            }
            Fate::Fold => {
                walk.steps[at].folded.push(child.id);
                continue;
            }
            Fate::Step => {}
        }
        if walk.steps.len() >= opts.max_steps.max(1) {
            // Count the step and everything it would have led to.
            walk.cut += count_steps(graph, child, opts);
            continue;
        }
        walk.steps.push(WalkStep {
            id: child.id,
            depth: child.depth,
            parent: Some(at),
            via: child.site,
            folded: Vec::new(),
            folded_external: 0,
        });
        let next = walk.steps.len() - 1;
        visit(graph, child, next, opts, walk);
    }
}

/// What the route does with one call. A single decision point, so the
/// walk and the step count in `cut` can never disagree about what a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Becomes a step of its own.
    Step,
    /// Internal, but not worth a step: a repeat or a trivial leaf.
    Fold,
    /// Outside the analyzed code.
    External,
}

fn fate(graph: &CodeGraph, child: &CallTreeNode, opts: &WalkOptions) -> Fate {
    let n = graph.node(child.id);
    if n.kind == NodeKind::External {
        return Fate::External;
    }
    let calls_only_externals = graph
        .neighbors_out(child.id)
        .all(|to| graph.node(to).kind == NodeKind::External);
    if child.repeat || (n.stats.lines_of_code <= opts.trivial_loc && calls_only_externals) {
        Fate::Fold
    } else {
        Fate::Step
    }
}

/// Steps `node`'s subtree would add (itself included).
fn count_steps(graph: &CodeGraph, node: &CallTreeNode, opts: &WalkOptions) -> usize {
    1 + node
        .children
        .iter()
        .filter(|c| fate(graph, c, opts) == Fate::Step)
        .map(|c| count_steps(graph, c, opts))
        .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{app_graph, call, id, plain};
    use lcw_core::EdgeKind;

    fn names(g: &CodeGraph, ids: &[NodeId]) -> Vec<String> {
        ids.iter()
            .map(|&i| g.node(i).qualified_name.clone())
            .collect()
    }

    fn step_names(g: &CodeGraph, w: &Walkthrough) -> Vec<String> {
        names(g, &w.steps.iter().map(|s| s.id).collect::<Vec<_>>())
    }

    #[test]
    fn steps_follow_the_order_the_code_runs() {
        let g = app_graph();
        let w = walkthrough(&g, id(&g, "app::main"), &WalkOptions::default()).unwrap();
        assert_eq!(
            step_names(&g, &w),
            vec![
                "app::main",
                "app::run",
                "app::io::load",
                "app::core::parse",
                "app::core::Lexer::next",
                "app::io::save",
            ]
        );
        assert_eq!(w.cut, 0);
        // Each step points at its caller and the line it is called from.
        let parse = &w.steps[3];
        assert_eq!(parse.parent, Some(1));
        assert_eq!(parse.depth, 2);
        assert_eq!(parse.via.map(|s| s.start_line), Some(22));
        assert_eq!(w.steps[0].parent, None);
        assert_eq!(w.steps[0].via, None);
    }

    #[test]
    fn externals_fold_into_their_caller() {
        let g = app_graph();
        let w = walkthrough(&g, id(&g, "app::main"), &WalkOptions::default()).unwrap();
        let load = &w.steps[2];
        assert!(load.folded.is_empty());
        assert_eq!(load.folded_external, 1);
    }

    #[test]
    fn a_trivial_leaf_folds_but_a_short_caller_stays_a_step() {
        let mut g = CodeGraph::new();
        let root = plain(&mut g, "m::root", "src/lib.rs", 1);
        let getter = plain(&mut g, "m::getter", "src/lib.rs", 10);
        let short = plain(&mut g, "m::short", "src/lib.rs", 20);
        let deep = plain(&mut g, "m::deep", "src/lib.rs", 30);
        g.node_mut(getter).stats.lines_of_code = 3;
        g.node_mut(short).stats.lines_of_code = 2;
        call(&mut g, root, getter, EdgeKind::DirectCall, 2);
        call(&mut g, root, short, EdgeKind::DirectCall, 3);
        call(&mut g, short, deep, EdgeKind::DirectCall, 21);

        let w = walkthrough(&g, root, &WalkOptions::default()).unwrap();
        assert_eq!(step_names(&g, &w), vec!["m::root", "m::short", "m::deep"]);
        assert_eq!(names(&g, &w.steps[0].folded), vec!["m::getter"]);
        // One line over the threshold is a step.
        let strict = WalkOptions {
            trivial_loc: 2,
            ..Default::default()
        };
        let w = walkthrough(&g, root, &strict).unwrap();
        assert_eq!(step_names(&g, &w)[1], "m::getter");
    }

    #[test]
    fn a_cycle_back_to_an_earlier_step_folds() {
        let mut g = CodeGraph::new();
        let a = plain(&mut g, "m::a", "src/lib.rs", 1);
        let b = plain(&mut g, "m::b", "src/lib.rs", 10);
        call(&mut g, a, b, EdgeKind::DirectCall, 2);
        call(&mut g, b, a, EdgeKind::DirectCall, 11);
        let w = walkthrough(&g, a, &WalkOptions::default()).unwrap();
        assert_eq!(step_names(&g, &w), vec!["m::a", "m::b"]);
        assert_eq!(names(&g, &w.steps[1].folded), vec!["m::a"]);
    }

    #[test]
    fn max_steps_cuts_and_counts_the_rest() {
        let g = app_graph();
        let main = id(&g, "app::main");
        let opts = WalkOptions {
            max_steps: 3,
            ..Default::default()
        };
        let w = walkthrough(&g, main, &opts).unwrap();
        assert_eq!(
            step_names(&g, &w),
            vec!["app::main", "app::run", "app::io::load"]
        );
        // parse, Lexer::next and save were left out.
        assert_eq!(w.cut, 3);
        // Zero still returns the root.
        let zero = WalkOptions {
            max_steps: 0,
            ..Default::default()
        };
        let w = walkthrough(&g, main, &zero).unwrap();
        assert_eq!(w.steps.len(), 1);
        assert_eq!(w.cut, 5);
    }

    #[test]
    fn max_depth_stops_the_route() {
        let g = app_graph();
        let opts = WalkOptions {
            max_depth: 1,
            ..Default::default()
        };
        let w = walkthrough(&g, id(&g, "app::main"), &opts).unwrap();
        assert_eq!(
            step_names(&g, &w),
            vec!["app::main", "app::run", "app::io::save"]
        );
    }

    #[test]
    fn an_unknown_or_external_root_has_no_walk() {
        let g = app_graph();
        let read = id(&g, "std::fs::read");
        assert!(walkthrough(&g, read, &WalkOptions::default()).is_none());
        assert!(walkthrough(&g, NodeId(9_999), &WalkOptions::default()).is_none());
        // A definition that calls nothing is a one-step walk.
        let orphan = id(&g, "app::orphan");
        let w = walkthrough(&g, orphan, &WalkOptions::default()).unwrap();
        assert_eq!(w.steps.len(), 1);
        assert!(w.steps[0].folded.is_empty());
    }
}
