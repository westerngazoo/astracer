# Live Code Walk & Analysis (`livewalk`)

A 100% Rust tool for **static analysis, interactive call-graph visualization
and code navigation** of repositories (Rust first; TypeScript, Python and Go
front ends). It is built as a **modular monolith** (a Cargo workspace) that
embodies its own engineering Manifesto - see [`AGENTS.md`](AGENTS.md).

The tool has three analysis layers plus a navigation layer:

1. **Parser & graph extraction** - build a call graph from source (tree-sitter
   by default; an optional rust-analyzer semantic backend for high precision).
2. **Engineering lenses** - static analysis: complexity, purity, memory/thread
   hazards, and architecture (Clean / Onion / MVC) & paradigm checks.
3. **Intelligent suggestions** - recommendations adapted to the detected
   industry vertical (embedded, game engine, backend, full-stack), aimed at
   targets of scalability, maintainability, robustness, latency and performance.
4. **Navigation** (`lcw-query`) - the questions you ask while walking an
   unfamiliar codebase: where does it start, how is it organized, what calls
   this and what does it call, how does control get from here to there.

## Architecture

```
                 +-----------+
                 |  lcw-core |  domain types (API boundary)
                 +-----------+
                   ^   ^   ^   ^
        +----------+   |   |   +-------------------+
        |              |   |                       |
+---------------+  +--------------+  +-----------+  +--------------+
| adapters      |  | analysis     |  | lcw-query |  | suggest      |
| (tree-sitter, |  | (Layer 2     |  | (naviga-  |  | (Layer 3     |
|  rust-analyzer)|  |  lenses)     |  |  tion)    |  |  advisors)   |
+---------------+  +--------------+  +-----------+  +--------------+
        \              |                 |   |  \          /
         \             v                 |   |   \        /
          \        +-----------+         |   |    +------+
           +------>| lcw-engine |<-------|---|-----------+
                   +-----------+         |   |
                    ^         ^          |   |
              +-----+         +------+   |   |
              |                      |   |   |
        +-----------+         +--------------------+
        |  lcw-cli  |<--------| apps/desktop (Tauri|<--+
        +-----------+         |  + Leptos + wgpu)  |
              ^               +--------------------+
              |                       ^
        +------------+                |
        | lcw-render |----------------+   (viewer feature / wasm)
        +------------+
```

Dependencies flow one way only (Principle I). `lcw-query` is pure (no I/O, no
GPU) so the CLI, the native viewer and the wasm webview all run the *same*
navigation code; `lcw-layout` and `lcw-render` support the renderer;
`lcw-telemetry` provides observability everywhere.

## Workspace layout

| Crate | Layer | Responsibility |
|-------|-------|----------------|
| `lcw-core` | - | Shared domain types (graph, metrics, diagnostics, suggestions). |
| `lcw-config` | - | The Manifesto as machine-readable TOML config. |
| `lcw-telemetry` | - | Lightweight `tracing` + counters (Principle III). |
| `lcw-adapter-treesitter` | 1 | Default Rust parser: tree-sitter + heuristic resolution. |
| `lcw-adapter-ts` / `-py` / `-go` | 1 | tree-sitter front ends for TypeScript, Python, Go. |
| `lcw-adapter-ra` | 1 | Optional **semantic** parser (rust-analyzer), behind the `semantic` feature. |
| `lcw-analysis` | 2 | Engineering lenses & quality metrics. |
| `lcw-suggest` | 3 | Vertical detection & target-driven suggestions. |
| `lcw-query` | 4 | Navigation: entry points, outline tree, node cards, flows, call trees, reachability. |
| `lcw-layout` | - | Force-directed graph layout, whole-graph or one box per crate (CPU by default; whole-graph GPU-compute behind the `gpu` feature). |
| `lcw-render` | - | `wgpu` renderer (native + WASM), crate boxes, module/flow views, highlighting. |
| `lcw-engine` | - | Orchestrator facade tying the layers together. |
| `lcw-agent` | - | Agent contract: fresh-cache repo loading, token budgets, the schema-1 JSON shared by `lcw --json` and `lcw-mcp`. |
| `lcw-cli` | - | Standalone CLI (`lcw`). |
| `lcw-mcp` | - | MCP (stdio) server exposing the navigation queries to AI coding agents. |
| `apps/desktop` | - | Tauri v2 shell + Rust/WASM UI with the Explorer sidebar. |

## Building

```bash
# Everything that doesn't need a GPU/webview:
cargo build

# Run the CLI against a repo:
cargo run -p lcw-cli -- analyze /path/to/repo --format summary

# Tests:
cargo test

# Install the task runner once, then use it from anywhere:
cargo install --path xtask

# What is missing before the UI will run:
lcw-dev doctor

# Native interactive viewer (winit + wgpu power mode):
lcw-dev view /path/to/repo

# The same graph in a browser, no Tauri and no GPU needed:
lcw-dev ui /path/to/repo

# Stay current: fast-forward this checkout to origin/main, and reinstall
# lcw-dev if the runner itself changed. Refuses rather than overwrite work.
lcw-dev update
```

`lcw-dev` is the developer task runner in [`xtask/`](xtask/): it checks the
environment first and names the exact command for anything missing. It has no
dependencies and no shell, so it behaves the same on macOS, Linux and Windows.

Install it rather than relying on the `cargo xtask` alias: cargo finds an alias
through `.cargo/config.toml`, which it discovers by walking up from the
*current* directory, so the alias exists only while your shell is inside this
repository — no use for pointing the tool at some other project from that
project's directory, which is the whole job. Inside this repo the alias is
there and `cargo xtask <task>` runs the same binary.

## Walking a codebase from the CLI

Every navigation command takes `--path <repo>` (default `.`), `--json` for a
machine-readable slice, `--semantic` for the rust-analyzer backend and
`--no-cache` to skip the cached graph.

```bash
# Where does it start? Ranked by how much code each entry drives.
lcw entries                    # main/_start, foreign-ABI exports, public roots, tests
lcw entries --kind exported    # kernel/WASM/FFI entries only
lcw entries --reach            # also measure reach for the public/private roots

# How is it organized? crate ▸ module ▸ type ▸ function, with cc / fan-in / fan-out.
lcw outline --depth 1          # collapse below top-level modules
lcw outline --filter parse     # only functions whose path contains "parse"

# What does main trigger, in source order? (↺ marks an already-expanded node)
lcw calls main --depth 3
lcw calls "Engine::analyze" --callers     # who can trigger this?

# One function: metrics, callers (inputs) and callees (outputs) with edge kind,
# multiplicity and call site.
lcw explain "Engine::analyze"

# How does control get from here to there?
lcw flow "parse_incremental" --from main
lcw flow "parse_incremental" --from main --snippets   # JSON with each hop's source
```

### Improving a codebase

```bash
lcw advise --path ../myrepo --exclude-tests
lcw advise --path ../myrepo --exclude-tests --dimension perf --json
lcw crates --path ../myrepo
lcw api garust --path ../myrepo   # what a crate exposes, re-exports included
lcw cfg "Engine::analyze"         # one function's branches, loops and early exits
```

`lcw advise` ranks findings P0 / P1 / P2, each with a dimension (`perf`,
`composability`, `incrementality`, `scalability`), a `file:line`, evidence
numbers, why it matters and a suggested fix. It covers `async fn`s that block
the executor on sync I/O (redb / rusqlite / sled transactions, `std::fs`,
blocking HTTP, password hashing; `spawn_blocking` / `block_in_place` and
`.await`ed calls are exempt), N+1 I/O in loops and iterator closures,
per-iteration clones of collections, I/O hot paths with many callers, god
types, oversized files, crate rebuild blast radius, crates no shipped binary
builds, cross-module call cycles, and missing timeouts / limits.
`--exclude-tests` (on every query command) leaves test, bench and example
code out. `lcw crates` shows the Cargo workspace: per-crate size,
dependencies, cross-crate calls, rebuild blast radius and critical path.
The underlying diagnostics (`async_blocking`, `n_plus_one`, `clone_in_loop`,
`cycle`) also show up in `lcw analyze`; extra blocking calls can be declared
in `livewalk.toml`:

```toml
[lenses]
blocking_calls = ["Store::load_blob", "my_db::*"]
blocking_depth = 4
```

Navigation commands load the cached `graph.sqlite` when it is newer than every
source file (otherwise they re-analyze and refresh it); `--no-cache` skips the
cached graph and re-runs the analysis.

### For AI coding agents

`lcw` answers the questions an agent would otherwise answer by reading whole
files: `span` gives the exact lines of a definition, `explain` its callers and
callees with call sites, `impact` the blast radius of a change. Every `--json`
output carries `"schema": 1`; `--budget <tokens>` (or `--compact`) trims lists
to fit, marking cuts with `<list>_more`; JSON is single-line unless `--pretty`
is given; external callees are only counted unless `--external`; an ambiguous
or unknown symbol prints candidates and exits with code 2.

```bash
lcw span "Engine::analyze"
lcw span "Engine::analyze" --code
lcw impact "Engine::analyze" --depth 3 --json
lcw callers "parse_incremental"
lcw --compact explain "Engine::analyze" --json
```

The same queries are served over MCP by `lcw-mcp`, which keeps each repo's
graph in memory between calls. Setup for Cursor and Claude Code, and which
command answers which question: [`docs/agents.md`](docs/agents.md).

Disk caches: `lcw cache list` and `lcw cache clean --yes` (or `scripts/livewalk-cache-clean.sh`; honors `LIVEWALK_CACHE_HOME`).

Fast mode (tree-sitter) links calls by name with qualifier checking. For Rust
method calls it infers the receiver type from the file (`self`, typed
parameters and `let` bindings, constructors, struct fields) and binds to that
type's method; common std method names (`map`, `get`, `expect`, `iter`...) on
an unknown receiver are not linked to repo methods, and calls inside macro
arguments (`assert_eq!`, `format!`, `vec!`...) are recognized. Other method
calls with an unknown receiver may still resolve to a same-named method in
another crate or stay external (only crates the caller depends on, per
`Cargo.toml`, are candidates). `--semantic` resolves them precisely (needs a
`--features semantic` build). See
[`docs/ARCHITECTURE_REVIEW.md`](docs/ARCHITECTURE_REVIEW.md) for the
precision rules and the roadmap.

## Desktop app

The Tauri app (`apps/desktop`) shows the graph with an **Explorer** sidebar:
a "Start here" list of entry points, the collapsible outline tree with a
filter, and a detail pane for the selected node with clickable callers and
callees, a "trace from here" flow (highlighted on the canvas), the bounded
call tree below the node, and back navigation. See
[`apps/desktop/README.md`](apps/desktop/README.md).

In the native viewer (`lcw view`): click to inspect, `f` to set a flow source
then click a target, `m` to jump to `main`, `o` to open the code in an editor.

`lcw analyze --format view` (viewer build) writes the laid-out graph the
frontend consumes, which lets the UI run in a plain browser against a fixture —
see the desktop README's *Browser dev mode*.

## VS Code / Cursor extension

`apps/vscode` hosts the same frontend in an editor webview (graph, Code and
Flow views, `↗` to open a function in the editor), plus **Show Flow to Here**,
callers / impact quick picks and an optional `N callers · impact` CodeLens. The
extension answers the webview by running `lcw view-data`, `lcw snippet` and
friends, which share `lcw_desktop_api::host` with the Tauri commands. Build
`lcw`, the frontend bundle and the `.vsix` in one step, then install it:

```sh
scripts/livewalk-dev.sh vscode
cursor --install-extension apps/vscode/livewalk-0.3.1.vsix
```

```sh
code --install-extension apps/vscode/livewalk-0.3.1.vsix
```

Set `livewalk.lcwPath` if `lcw` is not on PATH. Details, settings and commands:
[`apps/vscode/README.md`](apps/vscode/README.md).

### Optional features

```bash
# Precise semantic call graph via rust-analyzer (heavy; loads the Cargo
# workspace). Falls back to tree-sitter automatically when not compiled in.
cargo build -p lcw-engine --features semantic

# GPU-compute layout (wgpu) for large graphs; falls back to CPU with no adapter.
cargo test -p lcw-layout --features gpu

# Performance benchmarks (Criterion) for parse + layout:
cargo bench -p lcw-adapter-treesitter -p lcw-layout
```

Both features are additive and off by default, so the fast path never pays for
`ra_ap_*` or `wgpu`. The desktop app exposes the matching `semantic` feature
(`cargo tauri dev -- --features semantic`).

The **desktop app** (Tauri v2 + Leptos/WASM) lives in `apps/desktop` and is kept
out of the main workspace (it has its own wasm/bundler build):

```bash
cd apps/desktop/src-tauri
cargo tauri dev
```

Configuration lives in [`livewalk.toml`](livewalk.toml).

## Status

Built phase by phase (see the plan):

1. Workspace, core types, config, telemetry — **done**
2. Layer 1 (tree-sitter adapter, engine, CLI: JSON/DOT/GraphML) — **done**
3. `lcw-layout` (CPU force-directed) + `lcw-render` (`wgpu`) native window — **done**
4. Tauri desktop app: Leptos shell + `lcw-render` in the webview — **done**
5. Layer 2 engineering lenses & metrics — **done**
6. Layer 3 suggestions & vertical detection — **done**
7. Hardening: semantic (rust-analyzer) backend (`semantic`), GPU-compute layout
   (`gpu`), streaming progress API, and Criterion benchmarks — **done**
8. Code navigation: `lcw-query`, `outline`/`entries`/`calls`/`explain`, the
   desktop Explorer + detail pane, qualifier-checked call resolution — **done**
