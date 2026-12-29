# 0004 · Link Rust trait methods to their implementations in Layer 1

- **Date:** 2026-12-02
- **Status:** accepted
- **Deciders:** Gustavo Delgadillo

## Context

A call through a trait object or a generic bound (`m.score(x)` with
`m: &dyn Model`) binds in fast mode to the trait's method declaration
(`model::Model::score`). That node is where the graph stops: nothing links
the declaration to the `impl Model for T` methods that run, so each impl
shows up as a root with no callers. A `flow` from an HTTP endpoint to the
model it uses is cut at exactly the point the design is meant to be
pluggable.

`EdgeKind::TraitDispatch` already exists, and the semantic backend produces
it. Fast mode has no way to produce it, because an impl method records only
its self type's module path (`model::Linear::score`), not which trait it
implements.

AGENTS.md rules out inventing edges, so linking by method name alone (every
`score` in the repo) is not an option. This ADR sets the evidence needed.

## Decision

1. **Record the evidence.** A file fragment lists its `impl Trait for Type`
   blocks as `{ module, trait_path, lines }`:
   - `module` is the impl's module path.
   - `trait_path` is the trait as written, with generic arguments dropped.
   - `lines` is the block's line range.

   A method declared inside a `trait` block gets a new `in_trait` flag.
2. **Resolve the trait.** A `trait_path` names the repo trait whose module
   path ends with it and is declared in a crate the impl's crate can see.
   - When several match, the nearest wins: same module, then same crate.
   - Two or more equally near is ambiguous, and nothing is linked.
   - A trait the repo does not declare (`Display`, `Iterator`) gets no edges.
3. **Link.** For each method `m` declared in a resolved trait `T`, there is
   one `TraitDispatch` edge from `T::m` to each method named `m` that sits
   in a block implementing `T`. The block is found by its file and line
   range, so two traits implemented on one type stay apart. The edge's site
   is the impl method's own span.
4. **No call-site fan-out.** Callers keep binding to the trait method, as
   today. The trait method becomes the hub that lists its implementations.

`CACHE_VERSION` goes up, because fragments carry a new table.

## Alternatives considered

- **Bind each call site straight to every impl.** This removes a hop, but a
  call with five implementations would draw five edges that each look
  certain. It also hides the trait method, which is the actual seam.
  Rejected.
- **Match impl methods by name and self type alone (no impl table).** This
  needs no new data, but it can't tell `impl A for T` from `impl B for T`
  when both define `run`. Rejected for precision.
- **Leave it to the semantic backend.** That backend is precise, but it is
  heavy and off by default. The default user keeps the cut flow. Rejected,
  as in ADR 0001.

## Consequences

- `flow`, `calls` and `impact` cross a trait seam. They list every
  implementation in the repo as a possible next step, even if only one is
  wired in at runtime. Layer 1 can't know which one is used, and the
  `trait` edge label says so.
- A trait with many implementations makes its method a high-fan-out node.
  That is accurate, but it can widen `impact` results.
- Implementations of foreign traits, and implementations in crates the
  trait's crate can't see, get no edges.
- `FileFragment` gains a table, and `NodeFlags` gains a flag. Both are
  optional in the serialized form, but the cache must be rebuilt.
