# T10: Shrink the MCP `tools/list` schema

Size: S · Area: MCP · Touches: `bins/lcw-mcp/src/server.rs` (`tool_list`,
the `instructions` string), `bins/lcw-mcp/tests/stdio.rs`, `docs/agents.md`

## Why
Every agent session that connects `lcw-mcp` pays for `tools/list` up front:
measured at 18.3 KB (about 4.6k tokens) for 14 tools. The tool descriptions
themselves are only 2.4 KB; the rest is the same six options (`repo`,
`language`, `budget`, `refresh`, `exclude_tests`, `keep_examples`) with long
descriptions, repeated in every tool (about 720 bytes each, 10 KB in all).

## What to do
1. Keep `repo` required on every tool (it is how the server picks a graph) with a
   one-line description.
2. Shorten the other five options' descriptions to a few words each and move the
   full explanation once into the server `instructions` string.
3. Offer `keep_examples` and `refresh` only where they change the answer (tools
   that read the graph); `languages` (T08) needs `repo` only.
4. Do not rename or remove any option that exists today; clients may send them.
   Unknown-to-the-schema options must still be accepted by `run_tool`.

## Done when
- `tools/list` for the MCP server is at most 9 KB (state the before/after bytes
  in the PR; the stdio test asserts an upper bound).
- A stdio test still calls a tool with `exclude_tests`, `budget` and `language`
  and gets the same result as before.
- `instructions` explains the shared options once.

## Verify
```sh
cargo test -p lcw-mcp --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

## Out of scope
- Changing what any tool returns (T11).
- Adding or removing tools.
