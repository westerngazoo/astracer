# 0002 · Control-flow diagram of one function

- **Date:** 2026-11-22
- **Status:** accepted
- **Deciders:** Gustavo Delgadillo

## Context

Livewalk shows how functions connect (call graph, the Flow tab's call tree,
`lcw flow`) but not what happens *inside* one function. When reading a long
function in the editor, the question is "which paths does this take": where it
branches, loops, returns early or bails out with `?`, and which calls sit on
which path. Today that means reading every line.

Constraints:
- The call graph stores no function bodies, only spans and metrics. A body's
  structure has to come from the source, on demand.
- Front ends render and never parse (AGENTS.md). The wasm frontend cannot run
  tree-sitter cheaply. Everything reaches it through `EngineTransport` (Tauri,
  VS Code bridge, fixtures).
- In VS Code the editor shows the code: the diagram must not repeat it, it
  must move the editor to the line a box stands for. VS Code cannot draw over
  the editor text, so an overlay lives in the Livewalk panel.
- Precision rule (AGENTS.md): show what the syntax proves, never guess.

## Decision

1. **Data model in `lcw-core`** (pure, serializable, language-neutral):
   `ControlFlow { function, span, nodes, edges, truncated }`.
   - Node kinds: `entry`, `exit`, `block` (consecutive straight-line
     statements), `branch` (`if`, `match`, `let … else`, `while` condition),
     `loop` (loop head), `return`, `panic` (`panic!`, `unreachable!`,
     `todo!`, `unimplemented!`). A `?` is not a box: the statement holding it
     ends its block, and an `error` edge runs from that block to the exit.
   - Each node has a 1-based line range and a short label (the condition or
     pattern text, cut to 60 chars). Each block lists the calls in it, as
     written (resolved to graph nodes later, so a box links to its callee).
   - Edge kinds: `next`, `true`, `false`, `arm` (with the pattern), `back`
     (loop back edge), `break`, `continue`, `error` (`?` to exit).
2. **Builder in `lcw-adapter-treesitter`** (Rust first): a pure function from
   source text and a function's span to a `ControlFlow`, unit-tested on
   snippets. Closures and `async` blocks are opaque statements, since their
   bodies run elsewhere. Labeled `break` / `continue` follow their label.
   The diagram is capped at 200 nodes (`truncated: true` past it) so a giant
   function stays readable. Other languages follow one per change, behind the
   same type.
3. **One query surface**: `lcw cfg <symbol> [--json]` (symbol lookup as
   `explain`, exit 2 on ambiguity), the MCP `cfg` tool, and a host API
   `control_flow` that the Tauri command and the VS Code extension both call.
   Calls in blocks are resolved against the graph there (`explain`'s
   callees), so the frontend gets node ids to click.
4. **Rendering in the frontend**: a pure top-down layered layout
   (`cfg_diagram.rs`, beside `flow_diagram.rs`, unit-tested natively) drawn
   as SVG in an overlay over the canvas. Clicking a box moves the editor to
   its first line (existing reveal). Clicking a call selects that function.
   Esc or ✕ closes it.
5. **Entry points**: a **Flow diagram** button on the node card (any host),
   and in VS Code a **Livewalk: Analyze Function** command (editor context
   menu and palette) for the function under the cursor, which opens the
   panel if needed and shows the overlay.

## Alternatives considered

- **Mermaid (or another JS diagram library) in the webview.** It is quick to
  get boxes on screen, but it adds a sizeable dependency to a wasm/Rust UI,
  its layout is not controllable for click-to-line mapping, and the CSP would
  need loosening. Rejected; the existing Flow tab already draws SVG itself.
- **Compute in the frontend with tree-sitter compiled to wasm.** It avoids a
  round trip, but it pulls the grammars into the bundle and breaks
  "front ends never parse". Rejected.
- **rust-analyzer / MIR for an exact CFG.** It is precise, including
  desugaring, but heavy, Rust-only and feature-gated by design. Rejected for
  the default path; a semantic backend can fill the same `ControlFlow` later.
- **A hover image over the function name.** It is the closest to "on the
  code", but it allows no clicks or scrolling, and the size is limited.
  Rejected as the main view; possible later.

## Consequences

- Positive: one command answers "what paths does this function take", with
  each box one click from its line and each call one click from its callee.
  The same data serves the CLI and AI agents (MCP).
- Negative: a new syntax walk per language to maintain, and a layout to keep
  readable (crossing edges in big `match`es). Macros other than the panic
  family are opaque: a `?` or `return` inside a macro is invisible. That is
  acceptable and documented.
- Scope of the first change: Rust only. Python, Go, TypeScript and C++ show
  "not available for this language yet" until their builders land.
- No graph, cache or store format change: the CFG is computed on demand from
  the current file, so it reflects the file as last saved without a
  re-analyze (the function is located by the graph's span, re-located by
  name if the file changed, as the editor sync already does).
