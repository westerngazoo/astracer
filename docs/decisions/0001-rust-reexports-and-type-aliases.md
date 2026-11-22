# 0001 · Model Rust re-exports and type aliases in Layer 1

- **Date:** 2026-11-22
- **Status:** accepted
- **Deciders:** Gustavo Delgadillo

## Context

Layer 1 (fast mode, `lcw-adapter-treesitter`) extracts only function
definitions and call sites. `pub use` and `type X = Y<...>;` items are
ignored. Two symptoms follow:

1. **A facade crate is empty to the graph.** `garust/src/lib.rs` is ~200
   lines of docs and `pub use garust_core::{...}`, `pub use garust_physics as
   physics`, and so on, but no `fn`. Focusing it in the editor finds nothing,
   so the panel stays on `examples/*::main`. There is no way to ask "what does
   this crate expose?".
2. **Calls through aliases do not resolve.** Measured on garust (2026-11-22,
   `lcw analyze -f json`, 1130 nodes, 272 external):

   | Unresolved callee shape | Nodes | Call sites |
   |---|---|---|
   | `Alias::f` (e.g. `Cga3::basis`, `Motor3::rotor`; `pub type Cga3 = Multivector<Cga3Sig, f64>`) | 66 | 668 |
   | Turbofish in the path (`Multivector::<A, T>::zero`) | 28 | 69 |
   | Fully re-exported path (`garust::physics::RigidBody::new`) | 0 | 0 |

   Callers write `use garust::Cga3;` and then `Cga3::basis()`. The qualifier
   `Cga3` binds today if a type named `Cga3` owns methods, but `Cga3` is an
   alias, so the call becomes external. Re-exported *paths* are rarely written
   out in full, so re-exports alone gain almost no edges. Aliases and
   turbofish account for the measured loss.

Constraints from `AGENTS.md`: an invented edge is worse than a missing one,
qualified calls must match their qualifier, and Layer-1 rules and
`CACHE_VERSION` do not change without a decision. That is why this is an ADR.

## Decision

Extend Layer 1 in three independent steps. Each step ships as its own PR, with
golden tests and a cache bump.

1. **Turbofish:** strip generic arguments from call-path segments before
   qualifier matching (`Multivector::<A, T>::zero` is matched as
   `Multivector::zero`). This is a resolution-only change and no new data.
2. **Type aliases:** record `type Name = Path<...>;` per module in the
   fragment, as `{ module, name, target_head }` with generics dropped. At
   resolution, a qualifier naming a visible alias is rewritten to its target
   type, following at most 4 hops and stopping on cycles, and then goes
   through the **existing** `has_qualifiers` / crate-visibility rules. An alias
   to a type the repo does not own stays external, as today.
3. **Re-exports:** record `pub use` items (`pub` and `pub(crate)` only,
   renames kept, globs marked). They feed two features:
   - **Resolution:** a written path through a re-export (`garust::physics::X`)
     is rewritten to the target path before matching. A glob re-export only
     rewrites when the target module really declares the name. It never
     invents one.
   - **Query:** `lcw_query::public_api(graph, crate)` returns the crate's own
     `pub` functions plus everything it re-exports, resolved to graph nodes
     where possible. It is exposed as `lcw api <crate>`, as an MCP `api` tool,
     and as the frontend's focus fallback. Focusing a crate root with no
     functions (`lib.rs`, `main.rs`, `mod.rs`) shows its public API instead
     of the first entry point.

Aliases and re-exports are stored as side tables on `CodeGraph`, not as
nodes, so node and edge counts and the existing queries keep their meaning.
`CACHE_VERSION` (5) and `STORE_VERSION` (4) are bumped in steps 2 and 3. Step
1 changes only the graphs built, so it bumps `CACHE_VERSION` alone.

## Alternatives considered

- **Heuristic crate-root focus without parsing (`lcw-query` only).** Show the
  public API of the crates a facade calls into. It is small and risk-free,
  but it cannot tell what is actually re-exported, and it fixes none of the
  668 alias calls. Rejected as the end state; it remains a fallback if step 3
  slips.
- **Rely on the rust-analyzer backend (`--semantic`, `lcw-adapter-ra`).** It
  already knows aliases and re-exports, but it is heavy, off by default and
  feature-gated by design (AGENTS.md: heavy dependencies stay off the fast
  path). The default user would see no change.
- **Model aliases and re-exports as graph nodes.** This reuses the node
  machinery, but it pollutes call counts, entries and lenses with non-callable
  items, and every query would have to filter them out. Rejected for side
  tables.

## Consequences

- Positive: in garust, up to ~740 call sites can move from external to
  resolved, so `flow`, `callers`, `impact` and advise get more complete. A
  facade crate gets a real "start here" view in the CLI, MCP and VS Code.
- Negative: every cached graph is rebuilt once per bump (steps 1-3). Fragments
  grow slightly. Two new resolution rules join the precision rules in
  `AGENTS.md` and must be documented there.
- Risks:
  - An alias to a generic type binds `Alias::f` to the generic type's methods,
    which is correct for `impl<A, T> Multivector<A, T>` but over-approximates
    when only a specialized impl defines `f`.
  - Glob re-exports and `#[cfg]`-gated `pub use` are approximated. Each risk
    gets an adversarial golden test (alias to a foreign type, alias cycle,
    glob without the name, re-export not visible from the caller's crate).
- Open questions: should non-Rust languages get the same treatment (Python
  `__init__.py` imports, TS `export * from`)? This ADR is out of scope for
  that; it would be a separate ADR.

## Amendment (2026-11-22, step 2)

Type aliases are needed only while resolving calls, so step 2 keeps them in
the fragments (`FileFragment::aliases`) and not on `CodeGraph`. It bumps
`CACHE_VERSION` (6 -> 7) but not `STORE_VERSION`. The side table on
`CodeGraph`, and the `STORE_VERSION` bump with it, arrive in step 3, where
`public_api` needs re-exports after resolution. garust after step 2:
resolved call sites 1881 -> 2551, externals 252 -> 185, and no previously
resolved edge lost.

## Amendment (2026-11-22, step 3)

Step 3 is split into three changes: **3a** records `pub use` items in
fragments and in a `CodeGraph` side table persisted by the store
(`STORE_VERSION` 4 -> 5, `CACHE_VERSION` 7 -> 8); **3b** adds the
`public_api` query with `lcw api` and the MCP `api` tool; **3c** makes the
frontend focus a function-less crate root on its public API.

Two scope changes from the decision above. Only fully `pub` uses are
recorded: `pub(crate)` re-exports are not public API, and nothing needs them
yet. Rewriting call paths through re-exports during resolution is
**deferred**: garust has 0 calls written through a re-exported path (its
callers `use garust::X;` and call `X::f`), so it would add a resolution rule
with no measured case. It comes back with a repo that shows the need, and a
measurement.
