//! Selection / flow-path **highlighting**: recolor a scene so one node, a flow
//! anchor and a traced path stand out and everything else recedes.
//!
//! Pure and target-agnostic (no GPU, no DOM): the native window, the headless
//! screenshot path and the wasm webview all call this and upload the result.

use std::collections::HashSet;

use crate::scene::{EdgeVertex, NodeInstance, SceneData};

/// Which of the selected node's edges light up when no path is traced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Incident {
    /// Calls into it: who calls the selection.
    In,
    /// Calls out of it: what the selection calls.
    Out,
    /// Both, each in its own colour.
    #[default]
    Both,
}

/// Colour of a lit incoming edge (a caller's call).
pub const IN_EDGE: [f32; 4] = [0.42, 0.86, 0.52, 0.9];
/// Colour of a lit outgoing edge (a call the selection makes).
pub const OUT_EDGE: [f32; 4] = [0.45, 0.68, 1.0, 0.9];

/// Produce recolored node instances and edge vertices that focus a selection
/// and/or a traced `path` (pick ids == node indices): bright selection, orange
/// flow anchor, blue path nodes, amber path edges, and everything else
/// dimmed. With no path, the selection's edges picked by `incident` light up
/// (incoming green, outgoing blue) and the nodes at their other end stay
/// bright; a path ignores `incident`.
pub fn highlight(
    scene: &SceneData,
    selected: Option<usize>,
    anchor: Option<usize>,
    path: &[usize],
    incident: Incident,
) -> (Vec<NodeInstance>, Vec<EdgeVertex>) {
    let sel = selected.map(|i| i as u32);
    let anchor = anchor.map(|i| i as u32);
    let on_path: HashSet<u32> = path.iter().map(|&i| i as u32).collect();
    let path_pairs: HashSet<(u32, u32)> = path
        .windows(2)
        .map(|w| (w[0] as u32, w[1] as u32))
        .collect();
    let lit = |a: u32, b: u32| -> Option<[f32; 4]> {
        if !path_pairs.is_empty() || sel.is_none() {
            return None;
        }
        let (into, out_of) = (sel == Some(b), sel == Some(a));
        match incident {
            Incident::In | Incident::Both if into && !out_of => Some(IN_EDGE),
            Incident::Out | Incident::Both if out_of => Some(OUT_EDGE),
            _ => None,
        }
    };
    let neighbours: HashSet<u32> = scene
        .edge_nodes
        .iter()
        .filter(|[a, b]| lit(*a, *b).is_some())
        .flat_map(|&[a, b]| [a, b])
        .collect();

    let mut nodes = scene.nodes.clone();
    for (i, inst) in nodes.iter_mut().enumerate() {
        let i = i as u32;
        if Some(i) == sel {
            inst.color = [1.0, 0.95, 0.5, 1.0];
            inst.radius *= 1.4;
        } else if Some(i) == anchor {
            inst.color = [1.0, 0.58, 0.30, 1.0];
            inst.radius *= 1.25;
        } else if on_path.contains(&i) {
            inst.color = [0.40, 0.85, 1.0, 1.0];
            inst.radius *= 1.2;
        } else if !neighbours.contains(&i) {
            inst.color[3] *= 0.16;
        }
    }

    let mut edges = scene.edges.clone();
    for (i, seg) in scene.edge_nodes.iter().enumerate() {
        let [a, b] = *seg;
        let vi = i * 2;
        let color = if path_pairs.contains(&(a, b)) {
            [0.98, 0.80, 0.30, 0.95]
        } else if let Some(c) = lit(a, b) {
            c
        } else {
            let mut c = edges[vi].color;
            c[3] *= if path_pairs.is_empty() { 0.10 } else { 0.05 };
            c
        };
        edges[vi].color = color;
        edges[vi + 1].color = color;
    }
    (nodes, edges)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> SceneData {
        let node = |x: f32, pick: u32| NodeInstance {
            center: [x, 0.0],
            radius: 5.0,
            color: [0.5, 0.5, 0.5, 1.0],
            pick_id: pick,
        };
        let v = |x: f32| EdgeVertex {
            pos: [x, 0.0],
            color: [0.7, 0.7, 0.7, 0.5],
        };
        SceneData {
            nodes: vec![node(0.0, 1), node(10.0, 2), node(20.0, 3)],
            edges: vec![v(0.0), v(10.0), v(10.0), v(20.0)],
            edge_nodes: vec![[0, 1], [1, 2]],
            min: [0.0, 0.0],
            max: [20.0, 0.0],
            ..Default::default()
        }
    }

    #[test]
    fn selection_without_path_lights_both_ways_in_two_colours() {
        // 0 -> 1 -> 2, node 1 selected: 0 calls it, it calls 2.
        let (nodes, edges) = highlight(&scene(), Some(1), None, &[], Incident::Both);
        assert!((nodes[1].radius - 7.0).abs() < 1e-6);
        assert_eq!(edges[0].color, IN_EDGE);
        assert_eq!(edges[1].color, IN_EDGE);
        assert_eq!(edges[2].color, OUT_EDGE);
        // Caller and callee stay bright.
        assert_eq!(nodes[0].color[3], 1.0);
        assert_eq!(nodes[2].color[3], 1.0);
    }

    #[test]
    fn in_lights_only_callers_and_out_only_callees() {
        let (nodes, edges) = highlight(&scene(), Some(1), None, &[], Incident::In);
        assert_eq!(edges[0].color, IN_EDGE);
        assert!((edges[2].color[3] - 0.05).abs() < 1e-6, "out edge dimmed");
        assert_eq!(nodes[0].color[3], 1.0);
        assert!((nodes[2].color[3] - 0.16).abs() < 1e-6, "callee dimmed");

        let (nodes, edges) = highlight(&scene(), Some(1), None, &[], Incident::Out);
        assert!((edges[0].color[3] - 0.05).abs() < 1e-6, "in edge dimmed");
        assert_eq!(edges[2].color, OUT_EDGE);
        assert!((nodes[0].color[3] - 0.16).abs() < 1e-6, "caller dimmed");
        assert_eq!(nodes[2].color[3], 1.0);
    }

    #[test]
    fn a_self_call_counts_as_outgoing() {
        let mut sc = scene();
        sc.edges.extend([sc.edges[2], sc.edges[2]]);
        sc.edge_nodes.push([1, 1]);
        let (_, edges) = highlight(&sc, Some(1), None, &[], Incident::Out);
        assert_eq!(edges[4].color, OUT_EDGE);
        let (_, edges) = highlight(&sc, Some(1), None, &[], Incident::In);
        assert!(edges[4].color[3] < 0.5);
    }

    #[test]
    fn nothing_selected_lights_nothing() {
        let (nodes, edges) = highlight(&scene(), None, None, &[], Incident::Both);
        assert!(nodes.iter().all(|n| (n.color[3] - 0.16).abs() < 1e-6));
        assert!(edges.iter().all(|e| (e.color[3] - 0.05).abs() < 1e-6));
    }

    #[test]
    fn path_colors_its_edges_and_dims_the_rest() {
        let (nodes, edges) = highlight(&scene(), Some(2), Some(0), &[0, 1, 2], Incident::In);
        assert_eq!(nodes[0].color, [1.0, 0.58, 0.30, 1.0]); // anchor
        assert_eq!(nodes[1].color, [0.40, 0.85, 1.0, 1.0]); // on path
        assert_eq!(nodes[2].color, [1.0, 0.95, 0.5, 1.0]); // selected
        assert_eq!(edges[0].color, [0.98, 0.80, 0.30, 0.95]);
        assert_eq!(edges[3].color, [0.98, 0.80, 0.30, 0.95]);

        // A path that skips the second edge dims it hard.
        let (_, edges) = highlight(&scene(), Some(1), Some(0), &[0, 1], Incident::In);
        assert!((edges[2].color[3] - 0.025).abs() < 1e-6);
    }
}
