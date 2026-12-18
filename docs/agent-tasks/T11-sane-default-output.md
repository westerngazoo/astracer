# T11: Cheap defaults for agents: caps, and text over JSON in MCP

Size: M · Area: CLI, MCP, agent JSON · Touches: `bins/lcw-cli/src/main.rs`
(`outline`, `entries` budgets), `bins/lcw-mcp/src/server.rs`,
`crates/lcw-agent/src/lib.rs` (`fit_json`/`fit_text`), `crates/lcw-agent/src/advise.rs`,
`docs/agents.md`

## Why
Measured with `lcw 0.1.1` on this repo (bytes, about 4 per token):
- A bare `lcw outline` prints 227,917 bytes (about 57k tokens); with `--compact`
  it is 5,436. An agent that forgets the flag pays 40x.
- MCP results are JSON text inside JSON: `explain` is 12.7 KB against 1.6 KB
  as text. The MCP budget (default 4000 tokens) is not enforced for `cfg`
  (24 KB), `calls` (25 KB JSON) or `advise` (about 15 KB).
- `advise` repeats boilerplate `why`/`fix` strings per finding kind (about 6.5 KB
  of its 14 KB).

## What to do
1. `outline` and `entries` get a default budget (1500 tokens) when no `--budget`
   is given and stdout is not a terminal. An explicit `--budget 0` keeps
   unlimited. The cut must say how much was dropped (`… +N more`), as other lists
   do.
2. MCP tools `explain`, `callers`, `callees`, `impact`, `walk` accept
   `format: "text" | "json"` and default to `"text"` (the same text the CLI
   prints). JSON stays one argument away; error objects stay JSON.
3. Make `cfg`, `calls`/`callees` and `advise` honor the budget through
   `fit_json`, like the other tools.
4. `advise`: print each kind's `why`/`fix` once (a `kinds` table) and reference
   it from the findings.

## Done when
- `lcw outline` piped to a file for this repo is at most 8 KB, with a `+N more`
  line; `lcw outline --budget 0` is unchanged.
- A stdio test checks that `explain` returns text by default, JSON with
  `format: "json"`, and that `cfg` on a large function is within the budget.
- Each new test fails if its change is reverted.
- `docs/agents.md` states the new defaults.

## Verify
```sh
cargo test -p lcw-cli -p lcw-mcp -p lcw-agent --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

## Out of scope
- JSON shape changes (T09) and the tool schema size (T10).
- Changing the text views themselves.
