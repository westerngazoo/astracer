# Livewalk for AI coding agents

`lcw` (CLI) and `lcw-mcp` (MCP server) answer structural questions about a
codebase from its call graph, so an agent can jump to the exact lines it needs
instead of reading whole files. Both give the same answers (compact text
or `"schema": 1` JSON), built by one crate (`lcw-agent`) on top of `lcw-query`.

## Install

Download the release binaries; no Rust toolchain or local build needed:

```bash
scripts/install-lcw.sh            # latest release, into ~/.cargo/bin
scripts/install-lcw.sh v0.2.0     # a given tag
```

It needs the GitHub CLI (`gh`) and puts `lcw` and `lcw-mcp` in
`LCW_INSTALL_DIR` (default `~/.cargo/bin`).

## Build

To work on Livewalk itself:

```bash
cd /Users/goose/projects/livewalk
cargo build --release -p lcw-cli -p lcw-mcp
```

Or `scripts/livewalk-dev.sh build-all`, which also checks the desktop app.
Binaries: `target/release/lcw` and `target/release/lcw-mcp`.

## Which command for which question

| Question | CLI | MCP tool |
|---|---|---|
| Does `lcw` understand this repo at all? (ask first) | `lcw languages --check` | `languages` |
| Exactly which lines define `X`? (to read or edit only those) | `lcw span X` / `--code` | `span` |
| What is `X`, who calls it, what does it call? | `lcw explain X --json` | `explain` |
| Who calls `X`, and on which line? | `lcw callers X` | `callers` |
| What does `X` call, in order? | `lcw calls X` | `callees` |
| What can break if I change `X`? | `lcw impact X --depth 3` | `impact` |
| How does control get to `X` (from which entry)? | `lcw flow X` / `--from main` | `flow` |
| Where does the program start? | `lcw entries` | `entries` |
| How is the code organized? | `lcw outline --depth 1` | `outline` |
| What is the symbol actually called? | `lcw search name` | `search_symbol` |
| How are the crates wired? What rebuilds when one changes? | `lcw crates --json` | `crates` |
| What should I improve first? | `lcw advise --exclude-tests --json` | `advise` |
| What does this crate expose? Where do I start in a facade crate? | `lcw api garust --json` | `api` |
| What paths does this function take (branches, loops, early returns, `?`)? | `lcw cfg "Engine::analyze" --json` | `cfg` |

### Is the language supported?

`lcw` reads Rust, TypeScript, Python, Go and C++, one language per run. Ask
before relying on it:

```sh
lcw languages --check   # supported: rust (31 files); unsupported: java (412 files)
```

Exit **0**: at least one supported language has files, use `lcw`. Exit **3**:
none does, so `lcw` cannot help here; use the normal flow (read files, grep).
Exit 2 keeps its meaning (ambiguous or unknown symbol), exit 1 is any other
failure. `lcw languages --json` gives `{"schema":1,"supported":[{"id","label","files"}],
"unsupported":[{"ext","files"}],"default":"rust"}`; the plain output lists only
supported languages and never claims the default one when nothing is found. In
a mixed repo `unsupported` shows what stays uncovered. A query that finds no
files for its language also exits 3 and names what is there (use `--language`
to pick another). `lcw languages --choices` keeps the old `[{"id","label"}]`
format the editor pickers use; agents should not use it.

A good loop before editing a function: `search` (if unsure of the name), then
`span` to get `file:start-end`, `explain` for its neighbours, and `impact`
before changing a signature. Read the returned range, not the whole file.

## Output conventions

- Every JSON object has `"schema": 1` at the top level.
- Locations are strings: `at` = definition `file:line`, `site` = call site
  `file:line` (in the caller's file), `span` = `file:start-end`. Spans include
  leading attributes and doc comments.
- A caller that makes the same call on several lines has one entry: `site` is
  the first call site (`file:line`) and `site_lines: [269, 271]` holds the
  other lines, all in `site`'s file, in `callers`, `calls` and `explain`. A
  single site has no `site_lines`. Only when the sites span several files does
  the entry carry `sites: [{"file":…,"line":…}]` with every one instead. Text
  shows them as `calls @ src/cas.rs:263, 269, 271`.
- CLI paths (text and JSON) are relative to the analyzed repository root,
  whatever the current directory: `lcw span X --path /abs/repo` prints
  `src/lib.rs:10-20`, not an absolute or `../`-prefixed path. Pass
  `--absolute-paths` to get absolute paths instead. The MCP server does the
  same, with `absolute_paths: true` as the opt-out (see below).
- `--budget <tokens>` shrinks lists until the output fits (about 4 bytes per
  token); a cut list gets a sibling `"<list>_more": N` in JSON and
  `... +N more` in text. `--compact` = a 1500-token budget. Both are global
  flags: `lcw --compact explain X --json`. `--budget 0` is unlimited.
  `outline` and `entries` print the whole repository when unbounded (`outline`
  is about 57k tokens on a mid-size repo), so when stdout is not a terminal
  (an agent's pipe) they default to 1500 tokens. An outline that does not fit
  collapses deeper scopes and ends with `… +N more line(s) collapsed`; narrow
  with `--filter` or `--depth`, or pass `--budget 0` for everything.
- JSON is single-line; add the global `--pretty` to indent it for humans.
- `lcw flow X --snippets` prints each hop's source under it,
  numbered and clipped to `--snippet-lines` (default 15); add `--json` to get
  each hop's full source as a `code` field instead.
- `lcw flow X` without `--from` tries every entry point — program mains, then
  foreign-ABI exports, spawned threads, uncalled roots (framework handlers,
  public API), then tests — and prints the one it used (JSON: `source`,
  `entry_kind`, and `test_only: true` when only tests reach `X`).
  `--all-entries` (MCP: `"all_entries": true`) gives one shortest path per
  entry. When nothing reaches `X` it says so and points at `lcw impact X`.
- External / unresolved callees (`Ok`, std methods, other crates) are left
  out of `explain` and only counted in `callees_external`; `--external`
  (MCP: `"external": true`) lists them.
- An ambiguous or unknown symbol prints candidates instead of failing silently,
  and the command exits with code 2:
  `{"schema":1,"error":"ambiguous","query":"new","candidates":[{"qualified_name":…,"at":…}]}`.
  Re-run with one of the qualified names.
- `--exclude-tests` leaves test code out of every answer (callers, impact,
  search, flow, `analyze` top lists): `#[test]`-style fns, `#[cfg(test)]`
  modules, `tests/` dirs, `test_*.py`, `*_test.go`, `*.test.ts` /
  `*.spec.ts`. It drops `examples/` and `benches/` too unless
  `--keep-examples`. MCP: `"exclude_tests": true` (and `"keep_examples"`).
- Rust call resolution reads `Cargo.toml`: a call only binds to a function
  in the caller's own crate or one it depends on (transitively; dev-deps
  only from tests, benches and examples), so two crates sharing a method name
  never get a false edge between them.
- stdout carries only the answer. Notes (for example "re-analyzed because 3
  files changed") go to stderr.

## Speed: the cached graph

Each analysis writes `graph.sqlite` under `~/.cache/livewalk/{hash}-{lang}/`
(or `$LIVEWALK_CACHE_HOME/livewalk/`). Query commands load it directly when it
is fresh: written for the same root, same number of source files, and no
source file modified since the analysis started. Otherwise they re-analyze
(incrementally, reusing unchanged files) and rewrite it. `--no-cache` skips the
cached graph and re-runs the analysis (unchanged files' parse results are still
reused).

## MCP server

`lcw-mcp` speaks MCP over stdio (newline-delimited JSON-RPC: `initialize`,
`tools/list`, `tools/call`).

`explain`, `callers`, `callees`, `impact` and `walk` answer in the same compact
text the CLI prints (several times smaller than the JSON); pass
`format: "json"` when you need fields. The other tools, and every error,
answer in schema-1 JSON. A text list cut by the budget ends in `+N more`.

Every tool takes `repo` (absolute path) plus
optional `language` (`rust`, `typescript`, `python`, `go`, `cpp`), `budget`
(default 4000 tokens, `0` = unlimited), `refresh` (force re-analysis) and
`exclude_tests` / `keep_examples` (drop test / example code). It
keeps each repo's graph in memory and re-checks source mtimes at most every
2 seconds, so repeated questions are answered from memory. Paths in results
are relative to `repo`; pass `absolute_paths: true` for absolute ones. Set
`LCW_MCP_LOG=info` to log tool timings to stderr.

Tools: `languages` (`{repo}` only; the same JSON as `lcw languages --json`),
`explain`, `callers`, `callees`, `impact`, `span`, `flow`, `outline`,
`entries`, `search_symbol`, `crates`, `api`, `cfg`, `advise`.

When a tool finds no files for its language it fails with the
`unsupported_language` error: `{"error":"unsupported_language","message",
"supported":[…],"unsupported":[…]}`. Empty `supported` means read files
instead; otherwise retry with `language`.

`crates` (CLI `lcw crates [--json]`) is the Cargo workspace view: per crate
`lines`, `functions`, `deps`, `dependents`, `rebuild` (crates recompiled when
it changes), `depth` (longest dependency chain below it), `calls_in` /
`calls_out` (distinct cross-crate caller→callee pairs), plus `calls` (pairs
per crate edge), the `critical_path`, and `not_shipped`: crates no
default-member binary or cdylib builds (`dev_only` = reached only from
tests, benches, examples or dev-dependencies; `unused` = nothing builds it).

`api` (CLI `lcw api [module] [--limit N] [--json]`) is a module's public
surface: `{"schema":1,"module":"garust","items":[…]}`, each item
`{name, kind, path, functions, at?, via?}`. `kind` is `function`, `type` (with
methods in the graph), `module` (functions in its subtree) or `item` (a type
alias, macro, constant or another library's item). Re-exports come first in
source order, each with `via` (its `pub use` line), then the module's own
public types and functions. Without a module it lists the modules
(`{"modules":[…]}`); an unknown one is `not_found` with that list (exit 2).

`cfg` (CLI `lcw cfg <symbol> [--json]`, Rust only for now) is one function's
control flow: `{"schema":1,"function":…,"at":"file:start-end","nodes":[…],"edges":[…]}`.
Nodes are `entry`, `exit`, `block`, `branch`, `loop`, `return`, `panic`, each
with `lines`, a `label` (condition, pattern, returned value), the `calls`
written in it and their graph `callees`; edges are `next`, `true`, `false`,
`arm` (with the pattern), `back`, `break`, `continue` and `error` (a `?`).
Another language answers `unavailable` (exit 2). A diagram over the token
budget (MCP default 4000) keeps its first boxes and the edges between them and
says so: `"truncated": true` and `"nodes_more": N`. Pass `budget: 0` (or
`--budget 0`) for the whole diagram.

`advise` (CLI `lcw advise [path] [--dimension perf|composability|incrementality|scalability|all] [--exclude-tests] [--limit N] [--json]`)
returns ranked findings: `{"schema":1,"counts":{"P0":2,"P1":13,"P2":5},"findings":[…]}`,
each finding `{priority, dimension, kind, title, at, symbol?, evidence:{…}, sites?:[…], why, fix}`.
`kind` is one of `async_blocking` (P0, one per crate, the other handlers in
`sites`), `n_plus_one`, `hot_io_path`, `god_type`, `crate_blast_radius`,
`cycle` (only cross-scope cycles; plain recursion is left out),
`clone_in_loop`, `big_file`, `crate_not_shipped`, `no_http_timeout`,
`server_limits`, `unbounded_channel`. The MCP tool sends `why` and `fix` once
per kind, in a `kinds` table (`{"kinds":{"n_plus_one":{"why","fix"}}}`), not on
each finding; the CLI keeps them on each finding. Pass `exclude_tests: true` so test
helpers do not dominate the hot paths. The budget cuts `findings` (with
`findings_more`).

### Cursor

Add to `~/.cursor/mcp.json` (or `.cursor/mcp.json` in a project):

```json
{
  "mcpServers": {
    "livewalk": {
      "command": "/Users/goose/projects/livewalk/target/release/lcw-mcp",
      "args": []
    }
  }
}
```

### VS Code (Copilot agent mode)

Add to the user-level `mcp.json` (macOS:
`~/Library/Application Support/Code/User/mcp.json`; or run
**MCP: Open User Configuration**). VS Code uses `servers`, not `mcpServers`,
and needs `type`:

```json
{
  "servers": {
    "livewalk": {
      "type": "stdio",
      "command": "/Users/goose/projects/livewalk/target/release/lcw-mcp",
      "args": []
    }
  }
}
```

Then open Copilot Chat in **Agent** mode and enable the `livewalk` tools from
the tools picker. A project-level `.vscode/mcp.json` with the same shape also
works.

### Claude Code

```bash
claude mcp add --scope user livewalk /Users/goose/projects/livewalk/target/release/lcw-mcp
claude mcp list
```

### Smoke test by hand

```bash
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"span","arguments":{"repo":"/Users/goose/projects/livewalk","symbol":"Engine::analyze"}}}' | /Users/goose/projects/livewalk/target/release/lcw-mcp
```

## Rule snippet for agent instructions

Paste into a project's `AGENTS.md` / `CLAUDE.md` / Cursor rule:

```text
Before reading a whole source file, check `lcw languages --check`: exit 0, locate code with Livewalk below; exit 3, lcw does not support this repo, use the normal flow (read files, grep).
- `lcw span <symbol>` gives file:start-end; read only that range.
- `lcw explain <symbol> --json` gives callers/callees with call sites.
- `lcw impact <symbol>` before changing a function's behavior or signature.
- `lcw search <name>` when unsure of a name. Exit code 2 means ambiguous/unknown: pick a qualified name from the candidates.
Use `--compact` (or `--budget N`) to keep output small. With the livewalk MCP server, use its tools of the same names.
```
