# T09: Stop repeating call sites in the JSON edges

Size: M · Area: agent JSON · Touches: `crates/lcw-agent/src/json.rs`
(`sites`, and the `site`/`sites` inserts in explain, call tree, walk, entries),
`apps/vscode/src/nav.ts`, `apps/vscode/src/advice.ts` (consumers), `docs/agents.md`

## Why
Measured with `lcw 0.1.1` on this repo, `explain "Server::run_tool" --json` is
12.7 KB (about 3.2k tokens) against 1.6 KB for the text view. Of the JSON,
57% is `site` plus `sites`:
- `site` is just `sites[0]`, so every edge says it twice.
- `sites` is `[{"file": ..., "line": ...}]`, repeating the same file string on
  every entry (about 3.5 KB of `file` keys in that one answer).
The text view prints the same facts as `server.rs:171, 184, 194`. Agents pay
for this on every `explain`, `calls`, `callers`, `walk` and `entries` call.

## What to do
1. Measure first: record the byte size of `explain`, `calls`, `callers` and `walk`
   `--json` for 3 symbols in this repo, before and after.
2. Keep `"site": "file:line"` (the first call site) and replace `sites` with a
   `"site_lines": [171, 184, 194]` list holding the *other* lines when all sites
   share the file; only fall back to full `{file, line}` objects when sites span
   several files. Omit the key when there is a single site.
3. Bump the schema only if a consumer cannot be updated in the same PR. Check
   every consumer first: `apps/vscode/src/nav.ts`, `apps/vscode/src/advice.ts`,
   the CLI/MCP tests, and `docs/agents.md`. Update them in this PR.

## Done when
- `explain --json` for `Server::run_tool` is at most 60% of its current size
  (state the before/after bytes in the PR).
- A test builds an edge with 3 sites in one file and one with sites in two files
  and asserts both shapes; reverting the change fails it.
- `apps/vscode` tests pass with the new shape.
- `docs/agents.md` documents `site` and `site_lines`.

## Verify
```sh
cargo test -p lcw-agent -p lcw-cli -p lcw-mcp --locked
(cd apps/vscode && npm test)
```

## Out of scope
- The text views, and anything that changes how calls are resolved.
- Renaming other fields or bumping `CACHE_VERSION`.
