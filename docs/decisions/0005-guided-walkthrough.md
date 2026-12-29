# 0005 · Guided walkthrough: the graph picks the route, a model narrates it

- **Date:** 2026-12-16
- **Status:** proposed
- **Deciders:** Gustavo Delgadillo

## Context

Livewalk answers questions about one symbol at a time: `explain` gives a
function's callers and callees, `flow` gives the paths between two
functions, and the viewer's **Explain** button sends a function's context to
a model (Ollama locally, or Gemini) for a prose summary. A newcomer's question
is usually wider: "how does a repo get analyzed?" The answer is a route
through many functions, read in order, with the design choices along it named.

The obvious build is to let a model walk the graph and tell the story. That
breaks the rule this repo is built on: inventing an edge is worse than
missing one. A model that picks the next step from names and prose will
sometimes name a function that is not called there, or that does not exist,
and the reader has no way to tell. Small local models (the default is
`qwen2.5-coder:7b`) make this more likely, and they are the ones worth
targeting, because they cost nothing and keep the code on the machine.

"Front ends render; they never traverse" applies too: a walkthrough built in
the viewer would not be available to the CLI, the MCP server or the webview.

## Decision

1. **The route is a query.** A new `Walkthrough` type in `lcw-query` turns an
   entry node into an ordered list of steps. Each step is a node, why it is
   on the route (the edge from the previous step and its call site), and what
   was folded away beneath it. It is built from the existing `call_tree` and
   `Exclusions`: depth-first in call-site order, skipping tests, externals
   and trivial leaves, with a step limit. It is pure and deterministic. The
   same entry always gives the same steps, and it works without any model.
2. **One route, every front end.** `lcw walk <symbol>` (with `--json`), an
   MCP `walk` tool and the viewer all render the same `Walkthrough`. The
   viewer steps through it with next and previous, highlighting the current
   node and showing its `span`.
3. **A question becomes candidates, never a name.** When the user asks in
   words, the model only proposes search terms. `lookup`/`suggest` and
   `entry_points` turn those into real nodes, and the user picks one when
   there is more than one. A name the graph does not hold is never used.
4. **The model narrates one step at a time.** Each step's prompt carries that
   node's source, the previous and next steps and the route so far. The
   model may explain, not extend: a step it mentions that is not in the route
   is not shown as a step. The prompt lives in `lcw-desktop-api` next to the
   Explain prompt, so every host asks the same thing. The model call stays in
   the host (the Tauri shell, or the agent's own model over MCP), as Explain
   does today.
5. **Patterns come in two labels.**
   - **Detected** means a structural rule found it, with the evidence shown.
     The first rule uses `TraitDispatch` edges (ADR 0004): a trait with
     several impls on the route is marked as dynamic dispatch, listing the
     impls. Further rules (an `enum` driven by a `match` as a state machine,
     a builder) are added one at a time, each with tests.
   - **Suggested** means the model named it. It is shown only with the code
     lines the model cites as evidence, and never in the same style as
     detected.

## Alternatives considered

- **Let the model walk the graph through tool calls.** This is the most
  flexible option, and agents can already do it over MCP. It was rejected as
  the product feature because the route would change between runs, would
  depend on model size, and could include steps the graph does not support.
- **Prose only, no route** (a longer Explain prompt with a deeper call tree).
  This is cheap, but the reader cannot click through the steps, and a 7B
  model loses track over a long context.
- **A hosted model only.** Narration would be better, but code would leave
  the machine and every walk would cost money. Gemini stays available as an
  option, not as a requirement.
- **Pattern detection by the model alone.** Rejected for the same reason as
  invented edges: a confident wrong label teaches the reader the wrong design.

## Consequences

- The walkthrough is useful without a model. The route, its order and the
  detected patterns all work offline, and a model only adds narration.
- Route quality depends on Layer 1. A call that stays `External` ends a
  branch early. This is visible, never invented.
- Turning a question into an entry is the weak point with small models. The
  user still has to pick between candidates at times, which is slower than a
  model that just answers.
- The ordering heuristic (call-site order, what counts as trivial) is a new
  rule to keep stable. It needs fixture tests in `lcw-query` like every
  other query.
- Detected patterns start as a short list, so most of the design on a route
  will go unnamed until more rules are written.
- Planned delivery, one PR each:
  1. `Walkthrough` in `lcw-query`, with `lcw walk` and the MCP tool.
  2. The viewer's step UI.
  3. Per-step narration.
  4. The first detected pattern.
