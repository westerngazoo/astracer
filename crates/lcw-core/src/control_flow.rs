//! The control flow of one function body (ADR 0002): where it branches,
//! loops, returns early or bails out, as boxes and arrows for a diagram.
//! Language-neutral and computed on demand from source by an adapter; it is
//! not part of the call graph or its store.

use serde::{Deserialize, Serialize};

/// What a box stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CfgNodeKind {
    /// Where the function starts.
    Entry,
    /// Where every normal path ends (falling off the end, `return`, `?`).
    Exit,
    /// Consecutive statements that run one after another.
    Block,
    /// A decision: `if`, `match`, `let … else`.
    Branch,
    /// A loop head (`loop`, `while`, `for`); its body leads back to it.
    Loop,
    /// An explicit `return`.
    Return,
    /// A call that never returns (`panic!`, `unreachable!`, `todo!`, …).
    Panic,
}

/// How control gets from one box to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CfgEdgeKind {
    /// Plain fall-through.
    Next,
    /// A condition held.
    True,
    /// A condition failed (or a loop finished).
    False,
    /// A `match` arm; the edge's label is its pattern.
    Arm,
    /// From the end of a loop body back to its head.
    Back,
    /// A `break` out of a loop.
    Break,
    /// A `continue` back to a loop head.
    Continue,
    /// An early error exit (`?`).
    Error,
}

/// One box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfgNode {
    /// Index in [`ControlFlow::nodes`].
    pub id: u32,
    pub kind: CfgNodeKind,
    /// Short text: the condition, the pattern, the returned value (one line,
    /// at most [`LABEL_MAX`] characters).
    pub label: String,
    /// 1-based lines of the source the box covers (inclusive).
    pub start_line: u32,
    pub end_line: u32,
    /// Calls made in the box, as written (`parse`, `Lexer::next`, `x.push`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<String>,
}

/// One arrow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfgEdge {
    pub from: u32,
    pub to: u32,
    pub kind: CfgEdgeKind,
    /// A `match` arm's pattern, cut like node labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// The control flow of one function. Node 0 is the entry and node 1 the
/// exit; the rest follow source order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlFlow {
    /// The function's name as written in its definition.
    pub function: String,
    /// 1-based lines of the whole definition (inclusive).
    pub start_line: u32,
    pub end_line: u32,
    pub nodes: Vec<CfgNode>,
    pub edges: Vec<CfgEdge>,
    /// The body had more than [`MAX_CFG_NODES`] boxes; the rest is cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// A graph function a box calls, to jump to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfgCallee {
    pub qualified_name: String,
    /// `file:line` of its definition.
    pub at: String,
}

/// One box as front ends receive it: a [`CfgNode`] plus the graph callees
/// whose call sites fall in its lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfgViewNode {
    pub id: u32,
    pub kind: CfgNodeKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// `[start, end]`, 1-based and inclusive.
    pub lines: [u32; 2],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callees: Vec<CfgCallee>,
}

/// A function's control flow as `lcw cfg --json`, the MCP `cfg` tool and the
/// desktop host hand it to front ends (the schema-1 envelope aside).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlFlowView {
    /// The function's qualified name.
    pub function: String,
    /// `file:start-end` of its definition.
    pub at: String,
    pub nodes: Vec<CfgViewNode>,
    pub edges: Vec<CfgEdge>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Most boxes in one diagram; a bigger function is cut so it stays readable.
pub const MAX_CFG_NODES: usize = 200;

/// Longest node or edge label, in characters.
pub const LABEL_MAX: usize = 60;

/// `text` on one line (whitespace runs collapsed), cut to [`LABEL_MAX`]
/// characters with a trailing `…`.
pub fn cfg_label(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= LABEL_MAX {
        return one_line;
    }
    let mut cut: String = one_line.chars().take(LABEL_MAX - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_one_line_and_cut() {
        assert_eq!(cfg_label("  x  >\n   0 "), "x > 0");
        let long = "a".repeat(100);
        let l = cfg_label(&long);
        assert_eq!(l.chars().count(), LABEL_MAX);
        assert!(l.ends_with('…'));
        assert_eq!(cfg_label(""), "");
    }

    #[test]
    fn control_flow_round_trips_through_json() {
        let cf = ControlFlow {
            function: "f".into(),
            start_line: 1,
            end_line: 3,
            nodes: vec![CfgNode {
                id: 0,
                kind: CfgNodeKind::Entry,
                label: String::new(),
                start_line: 1,
                end_line: 1,
                calls: vec![],
            }],
            edges: vec![CfgEdge {
                from: 0,
                to: 0,
                kind: CfgEdgeKind::Arm,
                label: Some("Some(x)".into()),
            }],
            truncated: false,
        };
        let json = serde_json::to_string(&cf).unwrap();
        assert!(
            !json.contains("truncated") && !json.contains("calls"),
            "{json}"
        );
        assert!(json.contains("\"kind\":\"arm\""), "{json}");
        let back: ControlFlow = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cf);
    }
}
