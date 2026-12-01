//! The control flow of one Rust function, for a diagram (ADR 0002).
//!
//! A structured walk of the body's syntax tree: straight-line statements merge
//! into blocks; `if`, `match` and `let … else` become branches; `loop`,
//! `while` and `for` become loop heads with back edges; `return`, `break`,
//! `continue`, `?` and the panic family end their path. Only what the syntax
//! proves: closures and `async` blocks are opaque (their bodies run
//! elsewhere), and other macros are plain statements.

use lcw_core::{
    cfg_label, CfgEdge, CfgEdgeKind as E, CfgNode, CfgNodeKind as K, ControlFlow, MAX_CFG_NODES,
};
use tree_sitter::Node as TsNode;

use super::{make_parser, node_text};

/// Macros that never return.
const DIVERGING_MACROS: &[&str] = &["panic", "unreachable", "todo", "unimplemented"];

/// Node ids of the two fixed boxes.
const ENTRY: u32 = 0;
const EXIT: u32 = 1;

/// The control flow of the function called `name` in `source` whose
/// definition starts nearest `near_line` (1-based), so a duplicate name
/// (`new` in two `impl`s) or a file edited since the analysis still finds the
/// right one. `None` when no such function has a body.
pub fn control_flow(source: &str, name: &str, near_line: u32) -> Option<ControlFlow> {
    let mut parser = make_parser().ok()?;
    let tree = parser.parse(source, None)?;
    let func = find_function(tree.root_node(), source, name, near_line)?;
    let body = func.child_by_field_name("body")?;
    let (start, end) = (first_line(func), last_line(func));
    let mut b = Builder::new(source);
    b.fixed(K::Entry, start);
    b.fixed(K::Exit, end);
    b.preds = vec![Pending::next(ENTRY)];
    b.block(body);
    let rest = std::mem::take(&mut b.preds);
    b.connect(rest, EXIT);
    Some(ControlFlow {
        function: name.to_string(),
        start_line: start,
        end_line: end,
        nodes: b.nodes,
        edges: b.edges,
        truncated: b.truncated,
    })
}

/// The `fn name` item whose start is nearest `near_line`.
fn find_function<'t>(
    root: TsNode<'t>,
    text: &str,
    name: &str,
    near_line: u32,
) -> Option<TsNode<'t>> {
    let mut best: Option<(u32, TsNode<'t>)> = None;
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() == "function_item"
            && n.child_by_field_name("name")
                .is_some_and(|id| node_text(id, text) == name)
        {
            let d = first_line(n).abs_diff(near_line);
            if best.map_or(true, |(bd, _)| d < bd) {
                best = Some((d, n));
            }
        }
        let mut cursor = n.walk();
        stack.extend(n.named_children(&mut cursor));
    }
    best.map(|(_, n)| n)
}

/// An edge waiting for the box that comes next.
struct Pending {
    from: u32,
    kind: E,
    label: Option<String>,
}

impl Pending {
    fn next(from: u32) -> Self {
        Pending {
            from,
            kind: E::Next,
            label: None,
        }
    }

    fn with(from: u32, kind: E) -> Self {
        Pending {
            from,
            kind,
            label: None,
        }
    }
}

struct LoopCtx {
    head: u32,
    /// `'outer` for a labeled loop.
    label: Option<String>,
    breaks: Vec<Pending>,
}

struct Builder<'a> {
    text: &'a str,
    nodes: Vec<CfgNode>,
    edges: Vec<CfgEdge>,
    /// Where control can be right now; empty after `return`, `break`, …
    preds: Vec<Pending>,
    /// The open block that further straight-line statements join.
    open: Option<u32>,
    loops: Vec<LoopCtx>,
    truncated: bool,
}

impl<'a> Builder<'a> {
    fn new(text: &'a str) -> Self {
        Builder {
            text,
            nodes: Vec::new(),
            edges: Vec::new(),
            preds: Vec::new(),
            open: None,
            loops: Vec::new(),
            truncated: false,
        }
    }

    fn fixed(&mut self, kind: K, line: u32) {
        let id = self.nodes.len() as u32;
        self.nodes.push(CfgNode {
            id,
            kind,
            label: String::new(),
            start_line: line,
            end_line: line,
            calls: Vec::new(),
        });
    }

    fn connect(&mut self, preds: Vec<Pending>, to: u32) {
        for p in preds {
            self.edges.push(CfgEdge {
                from: p.from,
                to,
                kind: p.kind,
                label: p.label,
            });
        }
    }

    /// A new box fed by the current predecessors, which it replaces. `None`
    /// when no path reaches it (code after `return` / `break`) or once the
    /// diagram is full.
    fn add(&mut self, kind: K, label: &str, start: u32, end: u32) -> Option<u32> {
        if self.preds.is_empty() {
            return None;
        }
        if self.nodes.len() >= MAX_CFG_NODES {
            self.truncated = true;
            return None;
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(CfgNode {
            id,
            kind,
            label: cfg_label(label),
            start_line: start,
            end_line: end.max(start),
            calls: Vec::new(),
        });
        let preds = std::mem::take(&mut self.preds);
        self.connect(preds, id);
        self.preds = vec![Pending::next(id)];
        self.open = None;
        Some(id)
    }

    /// An error edge from box `from` to the exit when `part` holds a `?`.
    fn try_exit(&mut self, from: u32, part: Option<TsNode>) -> bool {
        let tries = part.is_some_and(has_try);
        if tries {
            self.edges.push(CfgEdge {
                from,
                to: EXIT,
                kind: E::Error,
                label: None,
            });
        }
        tries
    }

    fn block(&mut self, block: TsNode) {
        let mut cursor = block.walk();
        let stmts: Vec<TsNode> = block.named_children(&mut cursor).collect();
        for s in stmts {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: TsNode) {
        match s.kind() {
            "line_comment" | "block_comment" | "attribute_item" | "empty_statement" => {}
            // Items declared in a body (fn, struct, use, …) do not run.
            k if k.ends_with("_item") || k == "use_declaration" => {}
            "expression_statement" => {
                if let Some(e) = s.named_child(0) {
                    self.expr(e, Some(s));
                }
            }
            "let_declaration" => self.let_decl(s),
            _ => self.expr(s, None),
        }
    }

    /// `e`, written as statement `stmt` when it is one (for its full span).
    fn expr(&mut self, e: TsNode, stmt: Option<TsNode>) {
        match e.kind() {
            "if_expression" => self.if_expr(e),
            "match_expression" => self.match_expr(e),
            "loop_expression" | "while_expression" | "for_expression" => self.loop_expr(e),
            "return_expression" => {
                let value = e.named_child(0);
                let text = value.map(|v| node_text(v, self.text)).unwrap_or_default();
                if let Some(id) = self.add(K::Return, &text, first_line(e), last_line(e)) {
                    self.preds = Vec::new();
                    self.edges.push(CfgEdge {
                        from: id,
                        to: EXIT,
                        kind: E::Next,
                        label: None,
                    });
                    self.try_exit(id, value);
                }
                self.preds.clear();
            }
            "break_expression" => self.break_expr(e),
            "continue_expression" => self.continue_expr(e),
            "block" => self.block(e),
            "unsafe_block" => {
                if let Some(inner) = e
                    .named_children(&mut e.walk())
                    .find(|c| c.kind() == "block")
                {
                    self.block(inner);
                }
            }
            "macro_invocation" if is_diverging(e, self.text) => {
                let name = node_text(e, self.text);
                self.add(K::Panic, &name, first_line(e), last_line(e));
                self.preds.clear();
            }
            _ => self.simple(stmt.unwrap_or(e)),
        }
    }

    /// A straight-line statement: joins the open block or starts one. A `?`
    /// in it ends the block with an error edge to the exit.
    fn simple(&mut self, s: TsNode) {
        if self.preds.is_empty() {
            return; // unreachable code after return / break
        }
        let calls = calls_in(s, self.text);
        let id = match self.open {
            Some(id) => {
                let n = &mut self.nodes[id as usize];
                n.end_line = n.end_line.max(last_line(s));
                for c in calls {
                    if !n.calls.contains(&c) {
                        n.calls.push(c);
                    }
                }
                id
            }
            None => {
                let label = node_text(s, self.text);
                let Some(id) = self.add(K::Block, &label, first_line(s), last_line(s)) else {
                    return;
                };
                self.nodes[id as usize].calls = calls;
                self.open = Some(id);
                id
            }
        };
        if self.try_exit(id, Some(s)) {
            self.open = None;
        }
    }

    fn let_decl(&mut self, s: TsNode) {
        let value = s.child_by_field_name("value");
        if let Some(alt) = s.child_by_field_name("alternative") {
            // `let PAT = VALUE else { diverges };`
            let pattern = s
                .child_by_field_name("pattern")
                .map(|p| node_text(p, self.text));
            let label = format!(
                "let {} = {}",
                pattern.unwrap_or_default(),
                value.map(|v| node_text(v, self.text)).unwrap_or_default()
            );
            let Some(b) = self.add(K::Branch, &label, first_line(s), first_line(alt)) else {
                return;
            };
            self.try_exit(b, value);
            self.preds = vec![Pending::with(b, E::False)];
            self.block(alt);
            self.preds = vec![Pending::with(b, E::True)];
            self.open = None;
            return;
        }
        match value {
            Some(v) if is_flow(v) => self.expr(v, None),
            _ => self.simple(s),
        }
    }

    fn if_expr(&mut self, e: TsNode) {
        let cond = e.child_by_field_name("condition");
        let label = format!(
            "if {}",
            cond.map(|c| node_text(c, self.text)).unwrap_or_default()
        );
        let end = cond.map_or(first_line(e), last_line);
        let Some(b) = self.add(K::Branch, &label, first_line(e), end) else {
            return;
        };
        self.try_exit(b, cond);
        self.preds = vec![Pending::with(b, E::True)];
        if let Some(then) = e.child_by_field_name("consequence") {
            self.block(then);
        }
        let mut out = std::mem::take(&mut self.preds);
        self.preds = vec![Pending::with(b, E::False)];
        self.open = None;
        if let Some(alt) = e
            .child_by_field_name("alternative")
            .and_then(|a| a.named_child(0))
        {
            if alt.kind() == "block" {
                self.block(alt);
            } else {
                self.expr(alt, None);
            }
        }
        out.append(&mut self.preds);
        self.preds = out;
        self.open = None;
    }

    fn match_expr(&mut self, e: TsNode) {
        let value = e.child_by_field_name("value");
        let label = format!(
            "match {}",
            value.map(|v| node_text(v, self.text)).unwrap_or_default()
        );
        let end = value.map_or(first_line(e), last_line);
        let Some(b) = self.add(K::Branch, &label, first_line(e), end) else {
            return;
        };
        self.try_exit(b, value);
        let mut out = Vec::new();
        let arms: Vec<TsNode> = e
            .child_by_field_name("body")
            .map(|body| {
                let mut c = body.walk();
                body.named_children(&mut c)
                    .filter(|a| a.kind() == "match_arm")
                    .collect()
            })
            .unwrap_or_default();
        for arm in arms {
            let pattern = arm
                .child_by_field_name("pattern")
                .map(|p| cfg_label(&node_text(p, self.text)));
            self.preds = vec![Pending {
                from: b,
                kind: E::Arm,
                label: pattern,
            }];
            self.open = None;
            if let Some(v) = arm.child_by_field_name("value") {
                if v.kind() == "block" {
                    self.block(v);
                } else {
                    self.expr(v, None);
                }
            }
            out.append(&mut self.preds);
        }
        self.preds = out;
        self.open = None;
    }

    fn loop_expr(&mut self, e: TsNode) {
        let label = loop_label(e, self.text);
        let (head_label, header) = match e.kind() {
            "while_expression" => {
                let c = e.child_by_field_name("condition");
                (
                    format!(
                        "while {}",
                        c.map(|c| node_text(c, self.text)).unwrap_or_default()
                    ),
                    c,
                )
            }
            "for_expression" => {
                let p = e
                    .child_by_field_name("pattern")
                    .map(|p| node_text(p, self.text));
                let v = e.child_by_field_name("value");
                let text = format!(
                    "for {} in {}",
                    p.unwrap_or_default(),
                    v.map(|v| node_text(v, self.text)).unwrap_or_default()
                );
                (text, v)
            }
            _ => ("loop".to_string(), None),
        };
        let end = header.map_or(first_line(e), last_line);
        let Some(head) = self.add(K::Loop, &head_label, first_line(e), end) else {
            return;
        };
        self.try_exit(head, header);
        let plain = e.kind() == "loop_expression";
        self.loops.push(LoopCtx {
            head,
            label,
            breaks: Vec::new(),
        });
        self.preds = vec![Pending::with(head, if plain { E::Next } else { E::True })];
        if let Some(body) = e.child_by_field_name("body") {
            self.block(body);
        }
        for p in std::mem::take(&mut self.preds) {
            self.edges.push(CfgEdge {
                from: p.from,
                to: head,
                kind: E::Back,
                label: None,
            });
        }
        let ctx = self.loops.pop().expect("pushed above");
        self.preds = ctx.breaks;
        if !plain {
            self.preds.push(Pending::with(head, E::False));
        }
        self.open = None;
    }

    /// The loop a `break` / `continue` leaves: its label's, else the innermost.
    fn target(&self, e: TsNode) -> Option<usize> {
        match child_label(e, self.text) {
            Some(l) => self
                .loops
                .iter()
                .rposition(|c| c.label.as_deref() == Some(l.as_str())),
            None => self.loops.len().checked_sub(1),
        }
    }

    fn break_expr(&mut self, e: TsNode) {
        let preds = std::mem::take(&mut self.preds);
        if let Some(i) = self.target(e) {
            self.loops[i]
                .breaks
                .extend(preds.into_iter().map(|p| Pending::with(p.from, E::Break)));
        }
        self.open = None;
    }

    fn continue_expr(&mut self, e: TsNode) {
        let preds = std::mem::take(&mut self.preds);
        if let Some(i) = self.target(e) {
            let head = self.loops[i].head;
            for p in preds {
                self.edges.push(CfgEdge {
                    from: p.from,
                    to: head,
                    kind: E::Continue,
                    label: None,
                });
            }
        }
        self.open = None;
    }
}

/// Expressions that shape control flow when used as a `let` value.
fn is_flow(e: TsNode) -> bool {
    matches!(
        e.kind(),
        "if_expression"
            | "match_expression"
            | "loop_expression"
            | "while_expression"
            | "for_expression"
            | "block"
            | "unsafe_block"
    )
}

fn is_diverging(mac: TsNode, text: &str) -> bool {
    mac.child_by_field_name("macro")
        .map(|m| node_text(m, text))
        .is_some_and(|name| DIVERGING_MACROS.contains(&name.rsplit("::").next().unwrap_or("")))
}

/// `'outer` for `'outer: loop { … }`.
fn loop_label(e: TsNode, text: &str) -> Option<String> {
    let mut c = e.walk();
    let found = e
        .children(&mut c)
        .find(|n| n.kind() == "label")
        .map(|l| node_text(l, text));
    found
}

/// The label a `break 'a` / `continue 'a` names.
fn child_label(e: TsNode, text: &str) -> Option<String> {
    loop_label(e, text)
}

/// Kinds whose bodies run elsewhere, so their calls and `?` are not this path's.
fn is_opaque(kind: &str) -> bool {
    matches!(kind, "closure_expression" | "async_block") || kind.ends_with("_item")
}

/// Whether `s` contains a `?` outside closures and `async` blocks.
fn has_try(s: TsNode) -> bool {
    let mut stack = vec![s];
    while let Some(n) = stack.pop() {
        if n.kind() == "try_expression" {
            return true;
        }
        if n.id() != s.id() && is_opaque(n.kind()) {
            continue;
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    false
}

/// Function and method calls in `s`, in reading order, without repeats;
/// calls inside closures and `async` blocks are left out. A method call is
/// `x.method` when its receiver is a plain name or field path, else
/// `.method`, so a chain reads `v.iter`, `.map`, `.collect`.
fn calls_in(s: TsNode, text: &str) -> Vec<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut stack = vec![s];
    while let Some(n) = stack.pop() {
        if n.id() != s.id() && is_opaque(n.kind()) {
            continue;
        }
        if n.kind() == "call_expression" {
            if let Some(f) = n.child_by_field_name("function") {
                let name = call_name(f, text);
                if !name.is_empty() && !found.iter().any(|(_, x)| *x == name) {
                    found.push((f.end_byte(), name));
                }
            }
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, n)| n).collect()
}

/// How a call's callee reads in a box (see [`calls_in`]).
fn call_name(f: TsNode, text: &str) -> String {
    let f = match f.kind() {
        // `parse::<u32>(…)`: the generic arguments are not the name.
        "generic_function" => f.child_by_field_name("function").unwrap_or(f),
        _ => f,
    };
    if f.kind() != "field_expression" {
        return cfg_label(&node_text(f, text));
    }
    let method = f
        .child_by_field_name("field")
        .map(|m| node_text(m, text))
        .unwrap_or_default();
    let receiver = f.child_by_field_name("value");
    let plain = receiver.is_some_and(|r| {
        matches!(r.kind(), "identifier" | "self" | "field_expression")
            && !node_text(r, text).contains(['(', '\n'])
    });
    match receiver {
        Some(r) if plain => cfg_label(&format!("{}.{method}", node_text(r, text))),
        _ => format!(".{method}"),
    }
}

fn first_line(n: TsNode) -> u32 {
    n.start_position().row as u32 + 1
}

fn last_line(n: TsNode) -> u32 {
    n.end_position().row as u32 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every edge as `from -kind-> to`, boxes named `Kind@line`.
    fn shape(cf: &ControlFlow) -> Vec<String> {
        let tag = |id: u32| {
            let n = &cf.nodes[id as usize];
            format!("{:?}@{}", n.kind, n.start_line)
        };
        cf.edges
            .iter()
            .map(|e| {
                let label = e
                    .label
                    .as_deref()
                    .map(|l| format!("({l})"))
                    .unwrap_or_default();
                format!("{} -{:?}{label}-> {}", tag(e.from), e.kind, tag(e.to))
            })
            .collect()
    }

    fn cfg(src: &str, name: &str) -> ControlFlow {
        control_flow(src, name, 1).unwrap_or_else(|| panic!("no fn {name}"))
    }

    fn has(cf: &ControlFlow, edge: &str) -> bool {
        shape(cf).iter().any(|e| e == edge)
    }

    #[test]
    fn straight_line_code_is_one_block_with_its_calls() {
        let cf = cfg(
            "fn f() {\n    let a = load();\n    a.save();\n    log(a);\n}\n",
            "f",
        );
        assert_eq!(
            shape(&cf),
            vec!["Entry@1 -Next-> Block@2", "Block@2 -Next-> Exit@5"]
        );
        let block = &cf.nodes[2];
        assert_eq!((block.start_line, block.end_line), (2, 4));
        assert_eq!(block.calls, vec!["load", "a.save", "log"]);
        assert_eq!(block.label, "let a = load();");
        assert_eq!((cf.start_line, cf.end_line), (1, 5));
    }

    #[test]
    fn method_chains_read_as_one_call_per_link() {
        let src = "fn f(v: Vec<u8>, s: S) {\n    let n = v.iter().map(conv).collect::<Vec<_>>();\n    s.inner.flush();\n    parse::<u32>(x);\n}\n";
        let cf = cfg(src, "f");
        assert_eq!(
            cf.nodes[2].calls,
            vec!["v.iter", ".map", ".collect", "s.inner.flush", "parse"]
        );
    }

    #[test]
    fn if_else_branches_and_joins() {
        let src = "fn f(x: i32) {\n    if x > 0 {\n        up();\n    } else {\n        down();\n    }\n    done();\n}\n";
        let cf = cfg(src, "f");
        for e in [
            "Entry@1 -Next-> Branch@2",
            "Branch@2 -True-> Block@3",
            "Branch@2 -False-> Block@5",
            "Block@3 -Next-> Block@7",
            "Block@5 -Next-> Block@7",
            "Block@7 -Next-> Exit@8",
        ] {
            assert!(has(&cf, e), "{e} missing in {:#?}", shape(&cf));
        }
        assert_eq!(cf.nodes[2].label, "if x > 0");
    }

    #[test]
    fn an_early_return_ends_its_path() {
        let src = "fn f(x: Option<u8>) -> u8 {\n    if x.is_none() {\n        return 0;\n    }\n    x.unwrap()\n}\n";
        let cf = cfg(src, "f");
        for e in [
            "Branch@2 -True-> Return@3",
            "Return@3 -Next-> Exit@6",
            "Branch@2 -False-> Block@5",
            "Block@5 -Next-> Exit@6",
        ] {
            assert!(has(&cf, e), "{e} missing in {:#?}", shape(&cf));
        }
        assert_eq!(cf.nodes[3].label, "0");
    }

    #[test]
    fn match_arms_carry_their_patterns() {
        let src = "fn f(x: Option<u8>) {\n    match x {\n        Some(0) => zero(),\n        Some(n) => {\n            many(n);\n        }\n        None => {}\n    }\n}\n";
        let cf = cfg(src, "f");
        for e in [
            "Branch@2 -Arm(Some(0))-> Block@3",
            "Branch@2 -Arm(Some(n))-> Block@5",
            "Branch@2 -Arm(None)-> Exit@9",
        ] {
            assert!(has(&cf, e), "{e} missing in {:#?}", shape(&cf));
        }
        assert_eq!(cf.nodes[2].label, "match x");
    }

    #[test]
    fn loops_have_back_edges_breaks_and_continues() {
        let src = "fn f(v: &[u8]) {\n    for x in v {\n        if *x == 0 {\n            continue;\n        }\n        if *x == 9 {\n            break;\n        }\n        use_it(x);\n    }\n    after();\n}\n";
        let cf = cfg(src, "f");
        assert_eq!(
            shape(&cf),
            vec![
                "Entry@1 -Next-> Loop@2",
                "Loop@2 -True-> Branch@3",
                "Branch@3 -Continue-> Loop@2",
                "Branch@3 -False-> Branch@6",
                "Branch@6 -False-> Block@9",
                "Block@9 -Back-> Loop@2",
                "Branch@6 -Break-> Block@11",
                "Loop@2 -False-> Block@11",
                "Block@11 -Next-> Exit@12",
            ]
        );
        assert_eq!(cf.nodes[2].label, "for x in v");
    }

    #[test]
    fn a_labeled_break_leaves_the_outer_loop() {
        let src = "fn f() {\n    'outer: loop {\n        loop {\n            break 'outer;\n        }\n    }\n    end();\n}\n";
        let cf = cfg(src, "f");
        assert!(has(&cf, "Loop@3 -Break-> Block@7"), "{:#?}", shape(&cf));
        // The inner loop never ends normally, so nothing leaves it.
        assert!(!shape(&cf).iter().any(|e| e.starts_with("Loop@3 -Back")));
    }

    #[test]
    fn a_question_mark_adds_an_error_exit_and_ends_the_block() {
        let src = "fn f() -> Result<(), E> {\n    let a = read()?;\n    let b = parse(a)?;\n    Ok(())\n}\n";
        let cf = cfg(src, "f");
        for e in [
            "Block@2 -Error-> Exit@5",
            "Block@2 -Next-> Block@3",
            "Block@3 -Error-> Exit@5",
            "Block@3 -Next-> Block@4",
        ] {
            assert!(has(&cf, e), "{e} missing in {:#?}", shape(&cf));
        }
    }

    #[test]
    fn a_question_mark_in_a_header_adds_an_error_exit() {
        let src = "fn f(p: P) -> Result<u8, E> {\n    if check()? {\n        a();\n    }\n    match parse()? {\n        _ => b(),\n    }\n    for e in read_dir(p)? {\n        c(e);\n    }\n    while next()? {\n        d();\n    }\n    let Some(v) = get()? else {\n        return Ok(0);\n    };\n    return conv(v)?;\n}\n";
        let cf = cfg(src, "f");
        for e in [
            "Branch@2 -Error-> Exit@18",
            "Branch@5 -Error-> Exit@18",
            "Loop@8 -Error-> Exit@18",
            "Loop@11 -Error-> Exit@18",
            "Branch@14 -Error-> Exit@18",
            "Return@17 -Error-> Exit@18",
        ] {
            assert!(has(&cf, e), "{e} missing in {:#?}", shape(&cf));
        }
    }

    #[test]
    fn a_header_without_a_question_mark_has_no_error_exit() {
        let src = "fn f(x: bool) {\n    if x {\n        a(|| y()?);\n    }\n}\n";
        let cf = cfg(src, "f");
        assert!(
            cf.edges.iter().all(|e| e.kind != E::Error),
            "{:#?}",
            shape(&cf)
        );
    }

    #[test]
    fn flow_after_a_return_draws_no_box() {
        let src = "fn f() -> u8 {\n    return 1;\n    if x() {\n        a();\n    }\n    loop {}\n    return 2;\n}\n";
        let cf = cfg(src, "f");
        assert_eq!(
            shape(&cf),
            vec!["Entry@1 -Next-> Return@2", "Return@2 -Next-> Exit@8"]
        );
    }

    #[test]
    fn let_else_branches_and_panics_end_paths() {
        let src = "fn f(x: Option<u8>) -> u8 {\n    let Some(v) = x else {\n        panic!(\"none\");\n    };\n    v\n}\n";
        let cf = cfg(src, "f");
        for e in ["Branch@2 -False-> Panic@3", "Branch@2 -True-> Block@5"] {
            assert!(has(&cf, e), "{e} missing in {:#?}", shape(&cf));
        }
        assert!(
            !shape(&cf).iter().any(|e| e.starts_with("Panic@3")),
            "panic leads nowhere"
        );
    }

    #[test]
    fn closures_are_opaque() {
        // The `return` and the `?` belong to the closure, not to `f`.
        let src = "fn f(v: Vec<u8>) -> u8 {\n    let g = |x: u8| { if x > 1 { return 2; } inner(x)? };\n    v.iter().map(g).count();\n    0\n}\n";
        let cf = cfg(src, "f");
        assert!(cf
            .nodes
            .iter()
            .all(|n| n.kind != K::Return && n.kind != K::Branch));
        assert!(cf.edges.iter().all(|e| e.kind != E::Error));
        assert!(!cf.nodes[2].calls.contains(&"inner".to_string()));
    }

    #[test]
    fn the_function_nearest_the_line_wins_and_unknown_names_are_none() {
        let src = "struct A;\nimpl A {\n    fn new() -> A {\n        A\n    }\n}\nstruct B;\nimpl B {\n    fn new() -> B {\n        if ok() { B } else { B }\n    }\n}\n";
        let a = control_flow(src, "new", 3).unwrap();
        assert_eq!(a.start_line, 3);
        let b = control_flow(src, "new", 9).unwrap();
        assert_eq!(b.start_line, 9);
        assert!(b.nodes.iter().any(|n| n.kind == K::Branch));
        assert_eq!(control_flow(src, "missing", 1), None);
        // A declaration without a body has no control flow.
        assert_eq!(control_flow("trait T { fn f(&self); }", "f", 1), None);
    }

    #[test]
    fn a_huge_function_is_cut_at_the_cap() {
        let mut src = String::from("fn f(x: u32) {\n");
        for i in 0..300 {
            src.push_str(&format!("    if x == {i} {{ hit({i}); }}\n"));
        }
        src.push_str("}\n");
        let cf = cfg(&src, "f");
        assert!(cf.truncated);
        assert!(cf.nodes.len() <= MAX_CFG_NODES);
        assert!(cf.edges.iter().all(|e| (e.to as usize) < cf.nodes.len()));
    }
}
