# AGENTS.md - Engineering Manifesto for Live Code Walk

This repository is both a tool *and* a reference implementation of its own
Manifesto. Any agent (human or AI) writing or reviewing code here MUST follow
the directives below. They exist to keep the architecture from degrading across
long editing sessions.

## The three universal principles

### Principle I - Strict modularity
- Every component is a self-contained black box behind a **closed interface**.
- Concrete seams in this repo: `LanguageAdapter` (Layer 1), `Lens` (Layer 2),
  `Advisor` (Layer 3), `EngineTransport` (frontend <-> engine), and the
  **navigation contract** in `lcw-query` (`NodeCard`, `Outline`, `EntryPoint`,
  `FlowPaths`, `CallTreeNode`).
- **Front ends render; they never traverse.** Any question about the graph
  (who calls what, where does a flow go, what is an entry point, how is the
  code organized) is answered by `lcw-query`, which is pure and compiles for
  the CLI, the native viewer and the wasm webview alike. Do not re-implement a
  search in a binary or a renderer.
- Crate dependencies flow **one way only** (see the diagram in `README.md`).
  Never add an upward or cyclic dependency. `lcw-core` depends on nothing heavy;
  `lcw-query` depends on `lcw-core` + `serde` only.
- Prefer isolating failures (small blast radius) over sharing mutable state.

### Principle II - Data-driven approach
- Favor flat, cache-friendly data structures over deep abstraction.
- Ids are plain `u32` newtypes; graphs are stored in contiguous arenas.
- Minimize heap allocation on hot paths; prefer `Copy` types and slices.
- In performance-critical subsystems (parsing giant repos, rendering) reach for
  Data-Oriented Design before adding indirection.

### Principle III - Native observability
- Instrumentation ships with the code, via `lcw-telemetry` (`tracing` + counters).
- It must stay *lightweight*: **no network exporters**, no added latency.
- Add spans/counters at layer boundaries, not in tight inner loops.

## Quality bar (Manifesto section 4)
When adding or changing code, keep an eye on:
- **Cyclomatic complexity** - prefer early returns / small functions; defaults
  flag functions above `metrics.cyclomatic_max` (10).
- **Test coverage** - cover critical paths and edge cases. Every crate has unit
  tests; the parser has golden (`insta`) tests; `lcw-query` has a hand-built
  fixture graph for every query.
- **Memory footprint** - avoid needless heap allocation; prefer the stack.
- **Clock-cycle latency** - matters most for the renderer and giant-repo runs.

## Precision rules for Layer 1 (fast mode)
- A call is linked to a definition only when the evidence supports it. A
  qualified call (`Type::f`, `module::f`) must match its qualifier; otherwise
  it stays an `External` node. Inventing an edge is worse than missing one:
  a wrong edge makes `flow`/`calls` lie, a missing one is visible as "external".
- Ambiguous short names resolve nearest-first: declared in the caller's own
  body, then same module, then same crate, then first declared.
- A call's syntax limits what it can name, and a same-named definition of
  the wrong kind is not evidence. In Rust, `x.f()` binds only to a method (a
  function taking `self`), a bare `f()` only to a free function (never a
  method or a `Type::f`), and a macro never to a function. In every language
  a bare `f()` never binds to a method; `x.f()` stays open where it may be a
  package or module function (`pkg.F()`, `os.path.join()`).
- Generic arguments are not qualifiers: `Type::<A, B>::f` matches like
  `Type::f`, after the call path as written gets the first chance at an exact
  match. A qualified-self path (`<T as Trait>::f`) keeps its `<...>`, since
  dropping it would leave a bare name free to bind anything
  ([ADR 0001](docs/decisions/0001-rust-reexports-and-type-aliases.md)).
- A type alias stands for its target (`Cga3::f` and a receiver typed `Cga3`
  resolve as `Multivector`'s) only when the name is not a type the repo owns,
  the alias's crate is visible to the caller, the visible aliases of that name
  agree (own module, then own crate, then all), and the chain ends within 4
  hops without looping. Otherwise the call stays as written.
- A trait method declared in the repo links to the methods of that name in
  the `impl Trait for Type` blocks that implement it (`TraitDispatch`), when
  the trait path names exactly one visible repo trait (nearest first: same
  module, then same crate). Calls still bind to the trait method, never
  straight to an impl, and a foreign trait gets no edges
  ([ADR 0004](docs/decisions/0004-rust-trait-dispatch-edges.md)).

## Coding conventions
- Rust 2021, `cargo fmt` clean, `cargo clippy` warning-free.
- `unsafe` requires a `// SAFETY:` comment explaining the invariant it upholds.
- Public items get doc comments; comments explain *why*, not *what*.
- Do not introduce a new third-party dependency without a clear reason.
- Heavy or API-unstable dependencies stay **off the fast path**: gate them behind
  an off-by-default Cargo feature with a graceful fallback (e.g. `semantic` →
  rust-analyzer in `lcw-adapter-ra`, `gpu` → wgpu compute in `lcw-layout`). The
  default `cargo build`/`cargo test` must never pull them in.
- The wasm frontend is not in the workspace: after touching `lcw-core`,
  `lcw-query` or `lcw-render`, run
  `cargo check --target wasm32-unknown-unknown` in `apps/desktop/frontend`.

## Navigating code with lcw (agents)
Prefer Livewalk over reading whole files (see [`docs/agents.md`](docs/agents.md)):

```sh
lcw span "Engine::analyze"
lcw explain "Engine::analyze" --json --compact
lcw impact "Engine::analyze" --depth 3
```

`span` gives `file:start-end` (read or edit only that range), `explain` the
callers/callees with call sites, `impact` the blast radius before a change.
Exit code 2 means the symbol was ambiguous or unknown; pick a qualified name
from the printed candidates. Exit code 3 means `lcw` does not support the repo's
language: run `lcw languages --check` first (exit 0, use `lcw`; exit 3, use the
normal flow of reading files and grep). The `lcw-mcp` server exposes the same tools.

## Layout
- `crates/` - the library crates (core, config, telemetry, adapters, analysis,
  suggest, query, agent, layout, render, engine).
- `bins/lcw-cli` - the standalone CLI.
- `bins/lcw-mcp` - the MCP (stdio) server for AI coding agents.
- `apps/desktop` - the Tauri v2 shell + Rust/WASM UI.
- `docs/` - CI notes and the architecture review (`ARCHITECTURE_REVIEW.md`).

## Delegated tasks
Small, self-contained tasks are queued in [`docs/agent-tasks/`](docs/agent-tasks/)
for any agent to pick up; the README there explains the loop. The short version:

- One task, one branch (`cursor/T07-go-spawns`, `agent/T03-...`), one PR titled
  `T07: <task title>`. The PR deletes the task's file, so the folder is the queue.
- Do what the task's **Done when** asks and nothing else; if the task turns out
  wrong or blocked, open a draft PR that says why instead of improvising.
- Never merge your own PR. A reviewer re-runs every check, mutation-tests the new
  tests, and merges or leaves review comments.
- Never: hand-edit a lockfile (let `cargo` write it), add a dependency the task does
  not name, skip/weaken/delete a test, touch Layer-1 resolution rules or
  `CACHE_VERSION`, or push to `main`.

Before opening a PR, run what applies and paste a one-line result for each.
Always:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

If you touched `lcw-render`, `lcw-layout` or the CLI viewer:

```sh
cargo clippy -p lcw-cli -p lcw-render -p lcw-layout --features lcw-cli/viewer,lcw-render/native,lcw-layout/gpu --all-targets --locked -- -D warnings
cargo test -p lcw-layout --features gpu --locked
```

If you touched `lcw-core`, `lcw-query`, `lcw-render` or `apps/desktop/frontend`:

```sh
cargo check --manifest-path apps/desktop/frontend/Cargo.toml --target wasm32-unknown-unknown --locked
cargo clippy --manifest-path apps/desktop/frontend/Cargo.toml --target wasm32-unknown-unknown --locked -- -D warnings
```

UI changes also run the browser tests in `apps/desktop/frontend/tests/` (each
file's header says how).
