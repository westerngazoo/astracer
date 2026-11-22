//! Layered top-down layout of one function's control-flow diagram (ADR 0002)
//! for the frontend's SVG overlay. Pure (no GPU, no DOM): it lives here, not in
//! the wasm frontend, so its tests run with the workspace.
//!
//! Boxes get a rank from the longest forward path from the entry (back edges
//! and `continue`s, which point up, do not count) and sit centred in rows by
//! rank, the exit last. Forward arrows are curves from a box's bottom to the
//! next box's top; arrows back up to a loop head run in their own lane on the
//! right, so they never cross the boxes.

use lcw_core::{CfgEdgeKind, ControlFlowView};

pub const BOX_W: f32 = 240.0;
pub const BOX_H: f32 = 48.0;
const GAP_X: f32 = 36.0;
const GAP_Y: f32 = 38.0;
const MARGIN: f32 = 24.0;
/// Width of one back-edge lane right of the rows.
const LANE: f32 = 14.0;

/// One box's place: top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub x: f32,
    pub y: f32,
    pub rank: u32,
}

/// One arrow, ready for an SVG `<path d=…>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub from: u32,
    pub to: u32,
    pub kind: CfgEdgeKind,
    /// What to print beside the arrow (`true`, an arm's pattern, `?`, …).
    pub label: Option<String>,
    pub d: String,
    /// Where the label goes.
    pub label_at: (f32, f32),
    /// Runs in a lane back up to a loop head.
    pub back: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CfgLayout {
    /// Indexed by node id.
    pub boxes: Vec<Placed>,
    pub routes: Vec<Route>,
    pub width: f32,
    pub height: f32,
}

/// Arrows that point back up the diagram.
fn is_back(kind: CfgEdgeKind) -> bool {
    matches!(kind, CfgEdgeKind::Back | CfgEdgeKind::Continue)
}

/// The text beside an arrow, if any.
fn edge_text(kind: CfgEdgeKind, label: Option<&str>) -> Option<String> {
    match kind {
        CfgEdgeKind::Next | CfgEdgeKind::Back => None,
        CfgEdgeKind::True => Some("true".into()),
        CfgEdgeKind::False => Some("false".into()),
        CfgEdgeKind::Arm => Some(label.unwrap_or("arm").to_string()),
        CfgEdgeKind::Break => Some("break".into()),
        CfgEdgeKind::Continue => Some("continue".into()),
        CfgEdgeKind::Error => Some("?".into()),
    }
}

/// Lay out `cf`. Node ids must be `0..nodes.len()` with 0 the entry and 1 the
/// exit (as `lcw cfg` produces); edges to unknown ids are skipped.
pub fn layout_cfg(cf: &ControlFlowView) -> CfgLayout {
    let n = cf.nodes.len();
    let exit = 1usize;
    let valid = |id: u32| (id as usize) < n;
    // Longest forward path from the entry. Forward edges form a DAG (every
    // edge that points up is a back or continue edge), so `n` rounds of
    // relaxation settle it; the cap only guards against a malformed input.
    let mut rank = vec![0u32; n];
    for _ in 0..n {
        let mut changed = false;
        for e in &cf.edges {
            if is_back(e.kind) || !valid(e.from) || !valid(e.to) || e.to as usize == exit {
                continue;
            }
            let r = rank[e.from as usize] + 1;
            if rank[e.to as usize] < r {
                rank[e.to as usize] = r;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if n > exit {
        rank[exit] = (0..n)
            .filter(|&i| i != exit)
            .map(|i| rank[i])
            .max()
            .unwrap_or(0)
            + 1;
    }

    // Rows by rank, boxes in id (source) order within a row.
    let ranks = rank.iter().copied().max().map_or(0, |m| m as usize + 1);
    let mut rows: Vec<Vec<usize>> = vec![Vec::new(); ranks];
    for (i, &r) in rank.iter().enumerate() {
        rows[r as usize].push(i);
    }
    let row_w = |k: usize| k as f32 * BOX_W + k.saturating_sub(1) as f32 * GAP_X;
    let widest = rows.iter().map(|r| row_w(r.len())).fold(BOX_W, f32::max);
    let mut boxes = vec![
        Placed {
            x: MARGIN,
            y: MARGIN,
            rank: 0
        };
        n
    ];
    for (r, row) in rows.iter().enumerate() {
        let x0 = MARGIN + (widest - row_w(row.len())) / 2.0;
        for (col, &i) in row.iter().enumerate() {
            boxes[i] = Placed {
                x: x0 + col as f32 * (BOX_W + GAP_X),
                y: MARGIN + r as f32 * (BOX_H + GAP_Y),
                rank: r as u32,
            };
        }
    }

    let mut routes = Vec::new();
    let mut lanes = 0usize;
    let lane_base = MARGIN + widest;
    for e in &cf.edges {
        if !valid(e.from) || !valid(e.to) {
            continue;
        }
        let (a, b) = (boxes[e.from as usize], boxes[e.to as usize]);
        let label = edge_text(e.kind, e.label.as_deref());
        if is_back(e.kind) || b.rank <= a.rank {
            lanes += 1;
            let lane_x = lane_base + lanes as f32 * LANE;
            let (y1, y2) = (a.y + BOX_H / 2.0, b.y + BOX_H / 2.0);
            let d = format!(
                "M {:.1} {y1:.1} L {lane_x:.1} {y1:.1} L {lane_x:.1} {y2:.1} L {:.1} {y2:.1}",
                a.x + BOX_W,
                b.x + BOX_W
            );
            routes.push(Route {
                from: e.from,
                to: e.to,
                kind: e.kind,
                label,
                d,
                label_at: (lane_x + 4.0, (y1 + y2) / 2.0),
                back: true,
            });
        } else {
            let (x1, y1) = (a.x + BOX_W / 2.0, a.y + BOX_H);
            let (x2, y2) = (b.x + BOX_W / 2.0, b.y);
            let mid = (y1 + y2) / 2.0;
            let d =
                format!("M {x1:.1} {y1:.1} C {x1:.1} {mid:.1}, {x2:.1} {mid:.1}, {x2:.1} {y2:.1}");
            routes.push(Route {
                from: e.from,
                to: e.to,
                kind: e.kind,
                label,
                d,
                label_at: ((x1 + x2) / 2.0 + 4.0, y1 + 14.0),
                back: false,
            });
        }
    }
    let width = lane_base + lanes as f32 * LANE + MARGIN + if lanes > 0 { 60.0 } else { 0.0 };
    let height = MARGIN * 2.0 + ranks as f32 * (BOX_H + GAP_Y) - GAP_Y;
    CfgLayout {
        boxes,
        routes,
        width,
        height: height.max(BOX_H + MARGIN * 2.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{CfgEdge, CfgNodeKind, CfgViewNode};

    fn view(kinds: &[CfgNodeKind], edges: &[(u32, u32, CfgEdgeKind)]) -> ControlFlowView {
        ControlFlowView {
            function: "f".into(),
            at: "a.rs:1-9".into(),
            nodes: kinds
                .iter()
                .enumerate()
                .map(|(i, &kind)| CfgViewNode {
                    id: i as u32,
                    kind,
                    label: String::new(),
                    lines: [1, 1],
                    calls: vec![],
                    callees: vec![],
                })
                .collect(),
            edges: edges
                .iter()
                .map(|&(from, to, kind)| CfgEdge {
                    from,
                    to,
                    kind,
                    label: (kind == CfgEdgeKind::Arm).then(|| "Some(x)".to_string()),
                })
                .collect(),
            truncated: false,
        }
    }

    use CfgEdgeKind::*;
    use CfgNodeKind::{Block, Branch, Entry, Exit, Loop};

    #[test]
    fn a_chain_stacks_with_the_exit_last() {
        let l = layout_cfg(&view(&[Entry, Exit, Block], &[(0, 2, Next), (2, 1, Next)]));
        let ranks: Vec<u32> = l.boxes.iter().map(|b| b.rank).collect();
        assert_eq!(ranks, vec![0, 2, 1]);
        assert!(l.boxes[0].y < l.boxes[2].y && l.boxes[2].y < l.boxes[1].y);
        assert!(l.routes.iter().all(|r| !r.back));
    }

    #[test]
    fn branches_sit_side_by_side_and_join_below() {
        // entry -> if(2) -true-> 3, -false-> 4; both -> 5 -> exit
        let l = layout_cfg(&view(
            &[Entry, Exit, Branch, Block, Block, Block],
            &[
                (0, 2, Next),
                (2, 3, True),
                (2, 4, False),
                (3, 5, Next),
                (4, 5, Next),
                (5, 1, Next),
            ],
        ));
        assert_eq!(l.boxes[3].rank, l.boxes[4].rank);
        assert!(l.boxes[3].x < l.boxes[4].x, "true branch on the left");
        assert!(l.boxes[5].rank > l.boxes[3].rank);
        let t = l.routes.iter().find(|r| r.kind == True).unwrap();
        assert_eq!(t.label.as_deref(), Some("true"));
    }

    #[test]
    fn loop_back_edges_run_in_lanes_and_do_not_change_ranks() {
        // entry -> loop(2) -true-> body(3) -back-> loop; loop -false-> exit; 3 -continue-> 2
        let l = layout_cfg(&view(
            &[Entry, Exit, Loop, Block],
            &[
                (0, 2, Next),
                (2, 3, True),
                (3, 2, Back),
                (3, 2, Continue),
                (2, 1, False),
            ],
        ));
        assert_eq!(
            (l.boxes[2].rank, l.boxes[3].rank, l.boxes[1].rank),
            (1, 2, 3)
        );
        let backs: Vec<&Route> = l.routes.iter().filter(|r| r.back).collect();
        assert_eq!(backs.len(), 2);
        let rightmost_box = l.boxes.iter().map(|b| b.x + BOX_W).fold(0.0, f32::max);
        for r in &backs {
            assert!(
                r.label_at.0 > rightmost_box,
                "lane right of the boxes: {r:?}"
            );
        }
        assert_ne!(backs[0].label_at.0, backs[1].label_at.0, "one lane each");
        assert!(l.width > rightmost_box);
    }

    #[test]
    fn everything_fits_and_arm_labels_show_their_pattern() {
        let l = layout_cfg(&view(
            &[Entry, Exit, Branch, Block, Block],
            &[
                (0, 2, Next),
                (2, 3, Arm),
                (2, 4, Arm),
                (3, 1, Next),
                (4, 1, Error),
                (9, 1, Next),
            ],
        ));
        for b in &l.boxes {
            assert!(b.x >= 0.0 && b.y >= 0.0);
            assert!(b.x + BOX_W <= l.width && b.y + BOX_H <= l.height);
        }
        assert_eq!(l.routes.len(), 5, "the edge from unknown node 9 is skipped");
        assert!(l
            .routes
            .iter()
            .any(|r| r.label.as_deref() == Some("Some(x)")));
        assert!(l.routes.iter().any(|r| r.label.as_deref() == Some("?")));
    }
}
