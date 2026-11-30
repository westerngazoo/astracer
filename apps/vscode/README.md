# Livewalk for VS Code / Cursor

The Live Code Walk call graph inside the editor: the same Explorer, canvas,
Code and Flow views as the desktop app, in a webview panel, plus jump-to-source
and a few editor integrations. All answers come from the `lcw` CLI; the
extension never traverses the graph itself.

## How it fits together

```
webview (Leptos/wasm frontend, VsCodeTransport)
   │  postMessage {type:"request", id, method, params}
   ▼
webview/bridge.js  ──►  extension host (src/panel.ts)
                          │  spawns lcw … --json
                          ▼
                        lcw view-data | snippet | languages | explain-prompt
                          │  (lcw_desktop_api::host — the same code the
                          │   Tauri commands call)
                          ▼
                        {type:"response", id, ok, result | resultJson | error}
                        {type:"progress", payload:{phase, message}}
                        {type:"focus", file, line?}   (editor → graph selection)
```

* The panel loads the Trunk build of `apps/desktop/frontend` from `media/`.
  Asset URLs are rewritten with `asWebviewUri`; the CSP allows only nonce'd
  scripts, webview resources and `'wasm-unsafe-eval'`.
* `bridge.js` installs `window.livewalkVsCode` before the wasm loads. The
  frontend detects it (`transport::host()` → `Host::VsCode`) and routes every
  `EngineTransport` call through it: `analyze` (→ `lcw view-data --json
  --progress`), `discoverLanguages` (→ `lcw languages`), `readSourceSnippet`
  (→ `lcw snippet`), `explainFunction` (→ `lcw explain-prompt`, then Ollama or
  Gemini from the extension host), `pickRepoFolder` (→ the editor's folder
  dialog) and `reveal` (open the file and select the function's span).
* There is one panel per project root (titled `Livewalk: <folder>`). It opens
  from the saved graph only when `lcw graph --json` reports it fresh (no
  source file newer than the store); otherwise it parses.
* While a load runs, the panel shows an overlay over the canvas (animated
  graph, project path, the current stage and a progress bar) and the editor
  shows a cancellable *Livewalk: loading <folder>* notification with the same
  stages. Cancel kills `lcw`; the overlay then says *Cancelled* and offers
  **Retry**. Errors show in the same place.
* `focus` messages select a function: `lcw_query::focus_target` picks the
  innermost function whose span contains the line (else the file's first
  function), and the panel selects it, centers the camera on it and opens its
  **Code** tab.

## Open Graph Here (right-click)

**Livewalk: Open Graph Here** is in the editor context menu, the editor tab
context menu and the Explorer context menu (files and folders), and in the
command palette.

1. The project root is resolved from what you clicked: the nearest folder with
   `Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml`, `CMakeLists.txt`,
   `compile_commands.json` or `.git`, never above the workspace folder. A
   member crate's `Cargo.toml` yields to the enclosing `[workspace]` one. A
   folder that has a marker is used as is.
2. If the project has several languages (`lcw languages`), the clicked file's
   language is used (`.rs` → Rust, `.cpp`/`.h`/`.hpp` → C++, `.ts` →
   TypeScript, `.py` → Python, `.go` → Go); otherwise you pick one.
3. A dialog asks *Load project graph for <root>?*, saying when a fresh saved
   graph makes it instant. Buttons: **Load**, **Choose another folder…** (a
   folder picker), **Load (don't ask again)** (turns off
   `livewalk.confirmBeforeLoad`) and Cancel.
4. The panel opens (or the existing one for that root comes forward), loads,
   and then shows what you were looking at: from the editor, the function
   under the cursor; from a file in the Explorer, the file's first function;
   from a folder, just the graph.

**Livewalk: Reveal in Graph** (editor context menu and palette) selects the
function under the cursor in its project's panel, opening the panel first if
needed.

## Editor sync

With `livewalk.syncEditor` on (the default), the editor and the open panel
follow each other:

* **Editor → panel.** Moving the cursor or switching to another file of the
  panel's project selects the function under the cursor (between functions,
  the nearest one; ties go to the one below, where a doc comment usually
  sits), after a 350 ms pause and without stealing focus. The **Code** tab
  shows that file, scrolled to the cursor line, which is marked in amber.
  Files outside every open panel's project are ignored.
* **Panel → editor.** Selecting a node (canvas, outline, run tree, callers,
  callees, flow hops, **Back**) or clicking a suggestion or diagnostic moves
  the editor to its definition. Clicking a line in the **Code** tab moves the
  editor to that line, and clicking the `file:start-end` header moves it to
  the definition. The editor keeps focus in the panel and reuses an editor
  already showing the file (else one beside the panel, as a preview tab).
  `↗` still opens the definition with focus and selects its whole span.

Sync works on the live buffer, unsaved edits included, not the analyzed line
numbers. Before revealing a node, the extension re-locates its definition in
the current text: first the language server's document symbols
(rust-analyzer, clangd, …) matched by name and enclosing `impl` / class /
module, then a grep for the definition (`fn name`, `def name`, `func name`,
`function name`, C++ `name(`), the duplicate nearest the analyzed line
winning; only if both fail does it use the analyzed line. The cursor is
mapped the same way (its enclosing live symbol, matched to the graph by name
and path, the nearest function as the last resort). The **Code** tab shows
the editor's text with the span relocated, so the amber cursor mark lines up
after edits, and says *File changed since analysis — Analyze to refresh the
graph* when the file is unsaved, was saved after the analyze, or the
definition moved.

Moves the panel makes are not followed back (an editor event that lands
inside a span the panel just revealed, within a second, is its echo), so the
two sides do not bounce. Line clicks work even with the setting off; turn it
off to stop both automatic directions. `livewalk.followCursor` is the older,
one-way setting and still makes the panel follow the cursor on its own.

## Advice in the Problems view

**Livewalk: Run Advice** runs `lcw advise --json` for the project of the active
file (root and language resolved as in *Open Graph Here*) and puts every
finding that has a `file:line` in the **Problems** view: P0 as a warning, P1
as information, P2 as a hint (advice never shows as an error). The message is
the title, then *Why* and *Fix*; the code is the finding's kind
(`n_plus_one`, `god_type`, ...) and the other sites (call sites, handlers) are
related locations you can click. A notification sums it up
(`19 findings: 0 P0, 11 P1, 8 P2`).

**Livewalk: Show Advice** lists every finding of the project ranked, the
crate-level ones without a source line included (`crate_blast_radius`,
`crate_not_shipped`); picking one with a location opens it. **Livewalk: Clear
Advice** removes them all.

Lines are the analyzed ones: after edits a diagnostic can sit a few lines off
until the next run. With `livewalk.advise.onSave` on, saving a file of a
project that already has advice re-runs it in the background.

## Build and install

Needs Rust (with the `wasm32-unknown-unknown` target), `trunk`, Node 20+ and npm.
From the repository root, one step builds `lcw`, the frontend bundle and the
`.vsix`:

```sh
scripts/livewalk-dev.sh vscode
```

Or by hand:

```sh
cargo build -p lcw-cli --bin lcw --release --locked
cd apps/desktop/frontend && trunk build --release && cd ../../vscode
npm ci
npm run media
npm run package
```

Install the result (`apps/vscode/livewalk-0.6.3.vsix`) into Cursor or VS Code:

```sh
cursor --install-extension apps/vscode/livewalk-0.6.3.vsix
```

```sh
code --install-extension apps/vscode/livewalk-0.6.3.vsix
```

If the `cursor` or `code` command is not on your PATH, the binaries are inside
the app bundles:

```sh
/Applications/Cursor.app/Contents/Resources/app/bin/cursor --install-extension apps/vscode/livewalk-0.6.3.vsix
```

```sh
"/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code" --install-extension apps/vscode/livewalk-0.6.3.vsix
```

Then reload the window (*Developer: Reload Window*).

Then make `lcw` reachable: put `target/release` on your PATH, or set
`livewalk.lcwPath` (example: `/Users/goose/projects/livewalk/target/release/lcw`).

## Commands

| Command | What it does |
| --- | --- |
| **Livewalk: Open Graph** | Palette: *Open Graph Here* for the active editor's file (else the first workspace folder). The `↗` button in the node card opens that function in the editor. |
| **Livewalk: Open Graph Here** | Right-click a file, folder, editor or tab: resolve its project, confirm, load and show the code you were looking at (see above). |
| **Livewalk: Reveal in Graph** | Select the function under the cursor in the graph panel (opens it if needed). Also in the editor context menu. |
| **Livewalk: Show Flow to Here** | Shortest call path from an entry point to the function under the cursor (`lcw flow`), as a quick pick; picking a hop jumps to it. Also in the editor context menu for every supported source file. |
| **Livewalk: Show Callers of Function at Cursor** | Direct callers with every call site (`lcw callers`); picking one jumps to the call. |
| **Livewalk: Toggle Caller CodeLens** | Turns `livewalk.codeLens` on or off. |
| **Livewalk: Analyze Function (flow diagram)** | The control-flow diagram of the function under the cursor (Rust): branches, loops, early returns and `?`, over the graph. Also in the editor context menu for `.rs` files, and as ◇ on the node card. |
| **Livewalk: Run Advice** | `lcw advise` findings for the active file's project in the Problems view (see *Advice*). |
| **Livewalk: Show Advice** | Every finding of the project, ranked, as a quick pick; picking one jumps to it. |
| **Livewalk: Clear Advice** | Removes the advice diagnostics. |

With CodeLens on, every function gets `N callers · impact` above it (one
`lcw symbols` call per file, about 40 ms on a cached 1300-function repo).
*callers* opens the callers quick pick; *impact* lists the transitive callers
and entry points within `livewalk.impactDepth` hops (`lcw impact`).

## Flow diagram of a function

**Livewalk: Analyze Function** (or ◇ on the node card) draws the function's
control flow over the canvas (`lcw cfg`, ADR 0002): `if` / `match` / `let … else`
as branches with true / false / pattern arrows, loop heads with their back
edges, `break` / `continue`, `return`, `?` (an error arrow to the end) and the
panic family. Clicking a box moves the editor to its lines and lists the
repository functions it calls; clicking one selects it. Esc closes the
diagram. Rust only for now; closures, `async` blocks and macros other than the
panic family are opaque.

## Languages

CodeLens, *Callers*, *Impact* and *Flow to Here* work in Rust (`.rs`),
TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), Python (`.py`, `.pyi`), Go (`.go`)
and C++ (`.cpp`, `.cc`, `.cxx`, `.h`, `.hpp`, ...). Each query runs on the
file's project root (resolved as in *Open Graph Here*) with `--language` from
the file's extension, so a Python file is never analyzed as Rust. Other files
(`.js`, `.c`, ...) get no lens and no queries. The extension activates in
workspaces with `Cargo.toml`, `go.mod`, `pyproject.toml`, `tsconfig.json`,
`CMakeLists.txt`, `compile_commands.json` or `livewalk.toml`, or when one of
those languages is opened.

## Settings

| Setting | Default | Meaning |
| --- | --- | --- |
| `livewalk.lcwPath` | `lcw` | The `lcw` binary. A bare `lcw` is looked up on PATH, then in `~/.cargo/bin`. |
| `livewalk.confirmBeforeLoad` | `true` | Ask before *Open Graph Here* loads a project. **Load (don't ask again)** sets it to `false`. |
| `livewalk.syncEditor` | `true` | Two-way sync between the editor and the open panel (see *Editor sync*). |
| `livewalk.followCursor` | `false` | Deprecated: one-way cursor following, kept for when `syncEditor` is off. |
| `livewalk.codeLens` | `false` | Show `N callers · impact` above functions. |
| `livewalk.codeLensLanguages` | all five | VS Code language ids that get the CodeLens (`rust`, `typescript`, `typescriptreact`, `python`, `go`, `cpp`, `c`). |
| `livewalk.impactDepth` | `3` | Caller hops for the impact lens. |
| `livewalk.advise.onSave` | `false` | Re-run advice for a project when one of its files is saved (once advice ran for it). |
| `livewalk.advise.excludeTests` | `true` | Leave test and example code out of advice (`--exclude-tests`). |
| `livewalk.ollamaModel` | `""` | Ollama model for **Explain** (falls back to `$OLLAMA_MODEL`, then `qwen2.5-coder:7b`). |

**Explain** with Gemini reads `GEMINI_API_KEY` from the environment the editor
was started from; Ollama is expected at `localhost:11434`. **Copy for Claude**
copies the markdown context to the clipboard, as on the desktop.

## Development

```sh
npm ci
npm test
```

`npm test` type-checks and runs the unit tests for the message protocol
(request → `lcw` argument mapping, progress parsing and stage fractions,
reveal ranges, focus messages, language mapping, the load prompt), project-root
resolution (markers, cargo workspaces, workspace-folder bounds) and the webview
HTML rewrite (asset URIs, nonces, CSP, initial language / cache / focus).

To work on the webview without an editor, serve it in a browser with a mocked
`acquireVsCodeApi` that answers through `lcw`, exactly like the extension
(reveal and folder-pick requests are printed instead):

```sh
npm run build
node scripts/webview-harness.js /path/to/repo 8790
```

Then open <http://127.0.0.1:8790/>. Set `LCW=/path/to/lcw` if `lcw` is not on
PATH. Progress streams to the page as it would from the extension. To look at
the loading overlay and the editor focus, hold each analyze for a few seconds
and start with a focused function:

```sh
DELAY_MS=4000 FOCUS=src/main.rs:20 node scripts/webview-harness.js /path/to/repo 8790
```

Push a focus message like *Reveal in Graph* would, or make the next analyze
fail or cancel (then press **Analyze**):

```sh
curl "http://127.0.0.1:8790/focus?file=src/lib.rs&line=42"
```

```sh
curl http://127.0.0.1:8790/fail-next
```

```sh
curl http://127.0.0.1:8790/cancel-next
```

## Known gaps

* Live relocation finds definitions the graph already has; a function added
  since the analyze is not in the graph until the next **Analyze** (the
  cursor in it selects the nearest known one), and the graph's calls and
  metrics are those of the analyzed version. A renamed function no longer
  matches by name, so its analyzed line is used. A file
  with no function in the graph (only `mod` lines, another language) shows a
  status message instead of the file.
* Clicking a line in the **Code** tab moves the editor but does not re-select
  the function that line belongs to in the graph.
* Freshness compares file modification times with the saved graph; a change
  that keeps mtimes (some checkouts) is not detected. **Analyze** always
  re-parses.
* Cancel is in the editor's progress notification only; the overlay has no
  cancel button of its own, and the desktop app cannot cancel an analyze.
* Fast mode is Rust-first: the other languages' graphs are coarser. In C++
  the live re-location has no text fallback, so after edits it relies on
  clangd's document symbols, else the analyzed line.
