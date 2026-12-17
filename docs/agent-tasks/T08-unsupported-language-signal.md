# T08: Tell agents when a repo's language is not supported

Size: M · Area: CLI, MCP, engine · Touches: `crates/lcw-engine/src/lib.rs`
(`discover_languages`), `bins/lcw-cli/src/host_cmd.rs`, `bins/lcw-mcp/src/server.rs`,
`docs/agents.md`, `AGENTS.md` (Navigating code with lcw)

## Why
An agent that is told "prefer `lcw` to reading files" needs one cheap question
first: *does `lcw` understand this repo?* Today it cannot get a straight answer
(measured on a scratch repo with a single `A.java`):

- `lcw languages` prints `rust	Rust` and exits 0. When nothing is detected it
  falls back to the config's default language (`discover_language_choices` in
  `crates/lcw-desktop-api/src/host.rs`), so it claims a language the repo does
  not have.
- `lcw span f` fails with `no source files found under …` and exit 1, the same
  code as any other error, so "unsupported" cannot be told from "symbol not
  found" without parsing the message.
- In a mixed repo (`lib.rs` + `A.java`), `lcw languages --json` lists only Rust.
  Java is invisible, so the agent does not learn that part of the repo is
  uncovered.

The right behavior for an agent is: supported, use `lcw`; not supported, fall
back to the normal flow (read files, grep). It can only do that if the signal is
explicit.

## What to do
1. **Report what is not supported too.** `discover_languages` counts files per
   supported language. Add a small table of well-known source extensions that
   have no adapter (`java`, `kt`, `cs`, `rb`, `php`, `swift`, `scala`, …) and
   count those as `unsupported`. Keep the verdict a pure function of the counts
   (`fn verdict(counts) -> Verdict`), apart from the directory walk, so it tests
   without a filesystem.
2. **`lcw languages --json`** becomes
   `{"schema": 1, "supported": [{"id","label","files"}], "unsupported":
   [{"ext","files"}], "default": "rust"}`. The plain text output stays
   `id<TAB>label` for what is supported. When nothing supported is found, print
   nothing for it: **never fall back to claiming the default language.**
3. **`lcw languages --check`**: prints one line (`supported: rust (31 files);
   unsupported: java (412 files)`) and exits **0** when at least one supported
   language has files, **3** when none does. Exit 2 keeps its meaning
   (ambiguous symbol), so 3 is new; document it next to 2.
4. **Queries say it too.** When a query finds no files for the language it would
   analyze, the error names what *is* there and suggests `--language`, and the
   process exits 3 instead of 1.
5. **MCP:** a `languages` tool returning the same JSON, and `unsupported_language`
   as the error code (with the detected lists) when a tool call hits case 4.
6. **Docs:** `docs/agents.md` and the "Navigating code with lcw" rule in
   `AGENTS.md` become: run `lcw languages --check`; exit 0, use `lcw`; exit 3,
   use the normal flow.

## Done when
- A Java-only fixture: `languages --json` has `supported: []` and `unsupported`
  lists `java`; `--check` exits 3; `span` exits 3 with a message naming `java`.
- A Rust + Java fixture: `supported` is `rust`, `unsupported` is `java`, and
  `--check` exits 0.
- The verdict function has unit tests for: only supported, only unsupported,
  mixed, empty, and an unknown extension (ignored, not counted).
- The MCP `languages` tool is in the stdio test, and the error code is checked.
- Each new test fails if the fix is reverted (the reviewer mutation-tests this).

## Verify
```sh
cargo test -p lcw-engine -p lcw-cli -p lcw-mcp --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

## Out of scope
- Adding a Java (or any) adapter.
- Choosing the language per directory in a polyglot monorepo; this task only
  reports that a repo is mixed.
- Anything that changes how calls are resolved, or `CACHE_VERSION`.
