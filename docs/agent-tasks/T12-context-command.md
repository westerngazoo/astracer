# T12: `lcw context`, one call instead of three

Size: M · Area: query, CLI, MCP · Touches: `crates/lcw-query` (reuse `NodeCard`,
add a small view type only if needed), `crates/lcw-agent/src/json.rs`,
`bins/lcw-cli/src/main.rs` + `nav.rs`, `bins/lcw-mcp/src/server.rs`, `docs/agents.md`

## Why
Locating and understanding one function takes three calls today: `span` for the
range, `span --code` (or a file read) for the body, then `explain` for callers
and callees. Transcripts of real agent sessions on this machine show long
chains of search and read calls to do exactly that (thousands of `grep`
followed by `sed -n`), so a single cheap call that answers "what is this and
who touches it" is the one most likely to replace them.

## What to do
Add `lcw context <symbol> [--lines N] [--limit N] [--json]` and an MCP `context`
tool, built only from existing `lcw-query` data (per the layering rule: front
ends render, they never traverse):
- header: qualified name, kind, `file:start-end`;
- the first N lines of the body (default 40) with a `… +M more lines` marker;
- the top `limit` callers and callees (default 5 each), each with `file:line` of
  the call site, and `+K more` counts;
- ambiguous or unknown symbols behave as `span` does (candidates, exit 2).
The text form must stay under about 1.5 KB for a typical function.

## Done when
- Unit test in `lcw-query` (or the view type's home) on the fixture graph: body
  cut at N lines, callers/callees capped with counts.
- CLI test: text output for a fixture function, and exit 2 on an ambiguous name.
- MCP stdio test calls `context` and checks the same fields.
- `docs/agents.md` adds the row "What is X, where is it, who touches it?" to the
  command table.
- Each new test fails if the behavior it checks is reverted.

## Verify
```sh
cargo test -p lcw-query -p lcw-agent -p lcw-cli -p lcw-mcp --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```
If `lcw-query` changed, also run the wasm check from `AGENTS.md`.

## Out of scope
- Batch mode (several symbols per call).
- Any change to how calls are resolved.
