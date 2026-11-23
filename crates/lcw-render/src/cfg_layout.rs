//! Layered top-down layout of one function's control-flow diagram (ADR 0002)
//! for the frontend's SVG overlay. Pure (no GPU, no DOM): it lives here, not in
//! the wasm frontend, so its tests run with the workspace.
//!
//! Boxes get a rank from the longest forward path from the entry (back edges
//! and `continue`s, which point up, do not count) and sit centred in rows by
//! rank, the exit last. Forward arrows are curves from a box's bottom to the
//! next box's top when nothing is in the way; the rest (long jumps, arrows
//! back up to a loop head) run through the gaps between rows and a lane
//! beside them, so no arrow crosses a box.

use lcw_core::{CfgEdgeKind, ControlFlowView};

pub const BOX_W: f32 = 240.0;
pub const BOX_H: f32 = 48.0;
const GAP_X: f32 = 36.0;
const GAP_Y: f32 = 38.0;
const MARGIN: f32 = 24.0;
/// Width of one lane beside the rows.
const LANE: f32 = 14.0;
/// Radius of a lane arrow's corners.
const CORNER: f32 = 6.0;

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

    // A forward arrow to the next row, or one whose straight curve clears
    // every row it passes, is drawn as that curve. Any other arrow would
    // cross boxes, so it leaves through the gap below its source, runs down
    // (forward) or up (back) a lane beside the rows and enters the gap above
    // its target: gaps and lanes hold no boxes. Forward lanes are on the
    // left, one per target (arrows to the same box, usually the exit, merge
    // like a bus); back lanes are on the right, one per arrow.
    let mut left_lanes: Vec<u32> = Vec::new();
    let mut plan = Vec::new();
    for e in &cf.edges {
        if !valid(e.from) || !valid(e.to) {
            continue;
        }
        let (a, b) = (boxes[e.from as usize], boxes[e.to as usize]);
        let back = is_back(e.kind) || b.rank <= a.rank;
        let path = if back {
            Path::Back
        } else if straight_is_clear(&boxes, a, b) {
            Path::Curve
        } else {
            let k = match left_lanes.iter().position(|&t| t == e.to) {
                Some(k) => k,
                None => {
                    left_lanes.push(e.to);
                    left_lanes.len() - 1
                }
            };
            Path::Left(k)
        };
        plan.push((e, path));
    }
    // Shift every box right to make room for the left lanes.
    let dx = if left_lanes.is_empty() {
        0.0
    } else {
        (left_lanes.len() + 1) as f32 * LANE
    };
    for b in &mut boxes {
        b.x += dx;
    }

    let mut routes = Vec::new();
    let mut lanes = 0usize;
    let lane_base = MARGIN + dx + widest;
    for (e, path) in plan {
        let (a, b) = (boxes[e.from as usize], boxes[e.to as usize]);
        let label = edge_text(e.kind, e.label.as_deref());
        let (x1, y1) = (a.x + BOX_W / 2.0, a.y + BOX_H);
        let (x2, y2) = (b.x + BOX_W / 2.0, b.y);
        let (d, label_at) = match path {
            Path::Curve => {
                let mid = (y1 + y2) / 2.0;
                (
                    format!(
                        "M {x1:.1} {y1:.1} C {x1:.1} {mid:.1}, {x2:.1} {mid:.1}, {x2:.1} {y2:.1}"
                    ),
                    ((x1 + x2) / 2.0 + 4.0, y1 + 14.0),
                )
            }
            Path::Left(k) => {
                let lane_x = MARGIN + dx - (k + 1) as f32 * LANE;
                // On the run to the lane, clear of a curve's label below
                // the same box.
                let gy1 = y1 + GAP_Y / 2.0;
                (lane_path(a, b, lane_x), ((x1 + lane_x) / 2.0, gy1 - 4.0))
            }
            Path::Back => {
                lanes += 1;
                let lane_x = lane_base + lanes as f32 * LANE;
                let mid = (a.y + b.y + BOX_H) / 2.0;
                (lane_path(a, b, lane_x), (lane_x + 4.0, mid))
            }
        };
        routes.push(Route {
            from: e.from,
            to: e.to,
            kind: e.kind,
            label,
            d,
            label_at,
            back: path == Path::Back,
        });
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

/// How one arrow is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Path {
    /// A curve from the source's bottom to the target's top.
    Curve,
    /// Down the `k`-th lane left of the rows.
    Left(usize),
    /// Up a lane right of the rows.
    Back,
}

/// Whether the curve from `a`'s bottom to `b`'s top (`b` below `a`) misses
/// every box in the rows between them. The curve stays between the two
/// centres horizontally, so a box clear of that span (plus the arrow's
/// stroke) is clear of the curve.
fn straight_is_clear(boxes: &[Placed], a: Placed, b: Placed) -> bool {
    let (c1, c2) = (a.x + BOX_W / 2.0, b.x + BOX_W / 2.0);
    let (lo, hi) = (c1.min(c2) - 2.0, c1.max(c2) + 2.0);
    boxes
        .iter()
        .filter(|p| p.rank > a.rank && p.rank < b.rank)
        .all(|p| p.x + BOX_W < lo || p.x > hi)
}

/// An arrow from `a`'s bottom through the gap below it, along the lane at
/// `lane_x`, through the gap above `b` and into `b`'s top, with rounded
/// corners. Every horizontal run is in a gap between rows and the vertical
/// run is outside them, so it never crosses a box.
fn lane_path(a: Placed, b: Placed, lane_x: f32) -> String {
    let (x1, x2) = (a.x + BOX_W / 2.0, b.x + BOX_W / 2.0);
    let gy1 = a.y + BOX_H + GAP_Y / 2.0;
    let gy2 = b.y - GAP_Y / 2.0;
    rounded(&[
        (x1, a.y + BOX_H),
        (x1, gy1),
        (lane_x, gy1),
        (lane_x, gy2),
        (x2, gy2),
        (x2, b.y),
    ])
}

/// An SVG path through `pts` (axis-aligned runs) whose corners are rounded
/// with a quadratic curve of radius up to [`CORNER`].
fn rounded(pts: &[(f32, f32)]) -> String {
    let Some(&(x0, y0)) = pts.first() else {
        return String::new();
    };
    let mut d = format!("M {x0:.1} {y0:.1}");
    for w in pts.windows(3) {
        let (p, c, n) = (w[0], w[1], w[2]);
        let r_in = CORNER.min(dist(p, c) / 2.0);
        let r_out = CORNER.min(dist(c, n) / 2.0);
        let a = toward(c, p, r_in);
        let b = toward(c, n, r_out);
        d.push_str(&format!(
            " L {:.1} {:.1} Q {:.1} {:.1}, {:.1} {:.1}",
            a.0, a.1, c.0, c.1, b.0, b.1
        ));
    }
    if let Some(&(xn, yn)) = pts.last() {
        d.push_str(&format!(" L {xn:.1} {yn:.1}"));
    }
    d
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// The point `r` from `from` toward `to`.
fn toward(from: (f32, f32), to: (f32, f32), r: f32) -> (f32, f32) {
    let l = dist(from, to);
    if l == 0.0 {
        return from;
    }
    (
        from.0 + (to.0 - from.0) * r / l,
        from.1 + (to.1 - from.1) * r / l,
    )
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
    use CfgNodeKind::{Block, Branch, Entry, Exit, Loop, Return};

    /// Points along an SVG path made of `M`, `L`, `Q` and `C` commands.
    fn samples(d: &str) -> Vec<(f32, f32)> {
        let t: Vec<String> = d
            .replace(',', " ")
            .split_whitespace()
            .map(String::from)
            .collect();
        let num = |i: usize| t[i].parse::<f32>().unwrap();
        let (mut i, mut cur, mut out) = (0, (0.0f32, 0.0f32), Vec::new());
        while i < t.len() {
            if t[i] == "M" {
                cur = (num(i + 1), num(i + 2));
                i += 3;
                continue;
            }
            let pts: Vec<(f32, f32)> = match t[i].as_str() {
                "L" => vec![(num(i + 1), num(i + 2))],
                "Q" => vec![(num(i + 1), num(i + 2)), (num(i + 3), num(i + 4))],
                "C" => vec![
                    (num(i + 1), num(i + 2)),
                    (num(i + 3), num(i + 4)),
                    (num(i + 5), num(i + 6)),
                ],
                c => panic!("unexpected path command {c} in {d}"),
            };
            i += 1 + pts.len() * 2;
            let mut ctrl = vec![cur];
            ctrl.extend(pts.iter().copied());
            // De Casteljau: a line is a degree-1 curve.
            for s in 0..=20 {
                let u = s as f32 / 20.0;
                let mut c = ctrl.clone();
                while c.len() > 1 {
                    c = c
                        .windows(2)
                        .map(|w| {
                            (
                                w[0].0 + (w[1].0 - w[0].0) * u,
                                w[0].1 + (w[1].1 - w[0].1) * u,
                            )
                        })
                        .collect();
                }
                out.push(c[0]);
            }
            cur = *pts.last().unwrap();
        }
        out
    }

    /// Every arrow stays out of every box (touching a box's edge, where an
    /// arrow starts or ends, is fine).
    fn assert_no_arrow_crosses_a_box(l: &CfgLayout) {
        for r in &l.routes {
            for (x, y) in samples(&r.d) {
                for (i, b) in l.boxes.iter().enumerate() {
                    let inside = x > b.x + 1.0
                        && x < b.x + BOX_W - 1.0
                        && y > b.y + 1.0
                        && y < b.y + BOX_H - 1.0;
                    assert!(
                        !inside,
                        "{}->{} crosses box {i} at ({x}, {y}): {}",
                        r.from, r.to, r.d
                    );
                }
            }
        }
    }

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

    #[test]
    fn an_early_return_jumps_around_the_rows_below_it() {
        // entry -> if(2) -true-> return(3) -> exit; -false-> 4 -> 5 -> 6 -> exit
        let l = layout_cfg(&view(
            &[Entry, Exit, Branch, Return, Block, Block, Block],
            &[
                (0, 2, Next),
                (2, 3, True),
                (2, 4, False),
                (3, 1, Next),
                (4, 5, Next),
                (5, 6, Next),
                (6, 1, Next),
            ],
        ));
        assert_no_arrow_crosses_a_box(&l);
        let jump = l.routes.iter().find(|r| (r.from, r.to) == (3, 1)).unwrap();
        assert!(!jump.back, "a long forward jump is not a back edge");
        let leftmost_box = l.boxes.iter().map(|b| b.x).fold(f32::MAX, f32::min);
        assert!(
            samples(&jump.d).iter().any(|p| p.0 < leftmost_box),
            "it runs in a lane left of the boxes: {}",
            jump.d
        );
    }

    #[test]
    fn back_edges_leave_below_and_miss_their_neighbours() {
        // loop(2) -true-> if(3) -true-> 4 -back-> 2; -false-> 5 -back-> 2;
        // loop -false-> exit. 4 sits left of 5 in its row.
        let l = layout_cfg(&view(
            &[Entry, Exit, Loop, Branch, Block, Block],
            &[
                (0, 2, Next),
                (2, 3, True),
                (3, 4, True),
                (3, 5, False),
                (4, 2, Back),
                (5, 2, Back),
                (2, 1, False),
            ],
        ));
        assert!(l.boxes[4].x < l.boxes[5].x);
        assert_no_arrow_crosses_a_box(&l);
    }

    #[test]
    fn jumps_to_the_same_box_share_one_lane() {
        // Two `?`s and the normal path all reach the exit from far above it.
        let l = layout_cfg(&view(
            &[Entry, Exit, Block, Block, Block, Block],
            &[
                (0, 2, Next),
                (2, 1, Error),
                (2, 3, Next),
                (3, 1, Error),
                (3, 4, Next),
                (4, 5, Next),
                (5, 1, Next),
            ],
        ));
        assert_no_arrow_crosses_a_box(&l);
        let lane_x = |from: u32| {
            let r = l
                .routes
                .iter()
                .find(|r| (r.from, r.to) == (from, 1))
                .unwrap();
            samples(&r.d).iter().map(|p| p.0).fold(f32::MAX, f32::min)
        };
        assert_eq!(lane_x(2), lane_x(3));
        assert_eq!(
            l.boxes[0].x,
            MARGIN + 2.0 * LANE,
            "room for exactly one lane"
        );
    }

    #[test]
    fn a_jump_with_a_clear_way_stays_a_straight_curve() {
        // match(2) arms to 3, 4 and straight to 5; 3 and 4 also go to 5.
        // The arm to 5 passes between 3 and 4.
        let l = layout_cfg(&view(
            &[Entry, Exit, Branch, Block, Block, Block],
            &[
                (0, 2, Next),
                (2, 3, Arm),
                (2, 4, Arm),
                (2, 5, Arm),
                (3, 5, Next),
                (4, 5, Next),
                (5, 1, Next),
            ],
        ));
        assert_eq!((l.boxes[2].rank, l.boxes[5].rank), (1, 3));
        let r = l.routes.iter().find(|r| (r.from, r.to) == (2, 5)).unwrap();
        assert!(r.d.contains(" C ") && !r.d.contains(" Q "), "{}", r.d);
        assert_eq!(
            l.boxes[0].x,
            MARGIN + (l.width - 2.0 * MARGIN - BOX_W) / 2.0
        );
        assert_no_arrow_crosses_a_box(&l);
    }

    #[test]
    fn labels_of_two_arrows_from_one_box_do_not_overlap() {
        // if(2) -true-> 3 -> 4 -> exit; -false-> 4, past 3 (so in a lane).
        let l = layout_cfg(&view(
            &[Entry, Exit, Branch, Block, Block],
            &[
                (0, 2, Next),
                (2, 3, True),
                (2, 4, False),
                (3, 4, Next),
                (4, 1, Next),
            ],
        ));
        assert_no_arrow_crosses_a_box(&l);
        let at = |k| l.routes.iter().find(|r| r.kind == k).unwrap().label_at;
        let (t, f) = (at(True), at(False));
        assert!(
            (t.0 - f.0).abs() > 40.0 || (t.1 - f.1).abs() > 12.0,
            "true at {t:?}, false at {f:?}"
        );
    }
}
