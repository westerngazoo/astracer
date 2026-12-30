//! Protocol handling and the tool implementations. Tools answer with what the
//! matching `lcw` command prints (both built by `lcw-agent`): compact text for
//! the navigation tools, schema-1 JSON otherwise or with `format: "json"`.
//! Unlike the CLI there is a default token budget, because MCP results land
//! straight in the agent's context.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lcw_agent::{json, text};
use lcw_agent::{Exclusions, LoadOptions, PathStyle, Repo};
use lcw_config::Language;
use lcw_core::{CodeGraph, NodeId};
use lcw_query::{CallTreeOptions, Direction, EntryKind, Lookup};
use serde_json::{json, Value};

/// Protocol revision we implement; we echo the client's when it sends one.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// Default token budget for tool results (`budget: 0` disables it).
const DEFAULT_BUDGET: usize = 4000;

/// How long a loaded graph is trusted before re-checking source mtimes.
const RECHECK_AFTER: Duration = Duration::from_secs(2);

/// One loaded repository and when its freshness was last verified.
struct Loaded {
    repo: Repo,
    /// `repo.graph` without tests / examples, built on first request.
    filtered: HashMap<Exclusions, CodeGraph>,
    checked: Instant,
}

/// Cache key: canonical root, language override, semantic mode, absolute
/// paths (the graph's file table is rewritten once per path style).
type RepoKey = (PathBuf, Option<Language>, bool, bool);

pub struct Server {
    repos: HashMap<RepoKey, Loaded>,
}

/// A tool failure, reported to the client as an `isError` result whose text
/// is a schema-1 error object.
struct ToolError(Value);

impl From<anyhow::Error> for ToolError {
    fn from(e: anyhow::Error) -> Self {
        if let Some((root, scan)) = lcw_agent::unsupported_language_scan(&e) {
            return ToolError(json::unsupported_language(&root.to_string_lossy(), &scan));
        }
        ToolError(json::error("failed", &format!("{e:#}")))
    }
}

type ToolResult = Result<Value, ToolError>;

impl Server {
    pub fn new() -> Self {
        Server {
            repos: HashMap::new(),
        }
    }

    /// Handle one stdin line; `None` for notifications (no reply).
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(
                    rpc_error(Value::Null, -32700, &format!("parse error: {e}")).to_string(),
                )
            }
        };
        let reply = match msg {
            Value::Array(batch) => {
                let out: Vec<Value> = batch.into_iter().filter_map(|m| self.handle(m)).collect();
                (!out.is_empty()).then_some(Value::Array(out))
            }
            m => self.handle(m),
        };
        reply.map(|r| r.to_string())
    }

    /// Handle one JSON-RPC message.
    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        // Notifications (no id) never get a reply.
        let id = id?;
        let result = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_list() })),
            "tools/call" => self.call(&params),
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, m)) => rpc_error(id, code, &m),
        })
    }

    fn call(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !tool_list().iter().any(|t| t["name"] == name) {
            return Err((-32602, format!("unknown tool: {name}")));
        }
        let started = Instant::now();
        let out = self.run_tool(name, &args);
        lcw_telemetry::info!(target: "lcw::mcp", tool = name, ms = started.elapsed().as_millis() as u64, "tool call");
        let (value, is_error) = match out {
            Ok(v) => (v, false),
            Err(ToolError(v)) => (v, true),
        };
        // A tool that answers in text returns it as a bare string; every JSON
        // result is an object.
        let text = match value {
            Value::String(s) => s,
            v => v.to_string(),
        };
        Ok(json!({
            "content": [{ "type": "text", "text": text }],
            "isError": is_error,
        }))
    }

    fn run_tool(&mut self, name: &str, args: &Value) -> ToolResult {
        let budget = match opt_u64(args, "budget") {
            Some(0) => None,
            Some(b) => Some(b as usize),
            None => Some(DEFAULT_BUDGET),
        };
        if name == "languages" {
            return languages_tool(args);
        }
        let (repo, g) = self.repo(args)?;
        // Relative graph paths are relative to this directory (see `repo`).
        let root = lcw_agent::repo_dir(&repo.root)
            .to_string_lossy()
            .into_owned();
        match name {
            "explain" => {
                let id = find(g, req_str(args, "symbol")?)?;
                let limit = opt_u64(args, "limit").unwrap_or(u64::MAX) as usize;
                let external = opt_bool(args, "external").unwrap_or(false);
                if wants_json(args)? {
                    return Ok(lcw_agent::fit_json(budget, |l| {
                        json::explain(g, id, l.min(limit), external).unwrap_or(Value::Null)
                    }));
                }
                let mut card = lcw_query::node_card(g, id)
                    .ok_or_else(|| ToolError(json::error("failed", "symbol out of range")))?;
                if !external {
                    card.outputs.retain(|c| !c.external);
                }
                let longest = card.inputs.len().max(card.outputs.len()).min(limit);
                Ok(text_result(budget, longest, |l| {
                    text::format_card(g, &card, l)
                }))
            }
            "callers" | "callees" => {
                let id = find(g, req_str(args, "symbol")?)?;
                let (dir, depth, width) = if name == "callers" {
                    (Direction::Callers, 1, 50)
                } else {
                    (Direction::Callees, 3, 12)
                };
                let depth = opt_u64(args, "depth").map_or(depth, |d| d as u32);
                let width = opt_u64(args, "width").map_or(width, |w| w as usize);
                let external = opt_bool(args, "external").unwrap_or(false);
                let tree = |l: usize| {
                    let opts = CallTreeOptions {
                        direction: dir,
                        max_depth: depth,
                        max_children: width.min(l).max(1),
                        include_external: external,
                    };
                    lcw_query::call_tree(g, id, &opts)
                };
                if wants_json(args)? {
                    return Ok(lcw_agent::fit_json(budget, |l| {
                        json::call_tree(g, &tree(l), dir, depth)
                    }));
                }
                Ok(text_result(budget, width, |w| {
                    text::format_call_tree(g, &tree(w), dir)
                }))
            }
            "impact" => {
                let id = find(g, req_str(args, "symbol")?)?;
                let depth = opt_u64(args, "depth").map_or(3, |d| d as u32);
                let imp = lcw_query::impact(g, id, depth)
                    .ok_or_else(|| ToolError(json::error("failed", "symbol out of range")))?;
                if wants_json(args)? {
                    return Ok(lcw_agent::fit_json(budget, |l| json::impact(g, &imp, l)));
                }
                Ok(text_result(budget, imp.callers.len(), |l| {
                    text::format_impact(g, &imp, l)
                }))
            }
            "walk" => {
                let id = find(g, req_str(args, "symbol")?)?;
                let defaults = lcw_query::WalkOptions::default();
                let opts = lcw_query::WalkOptions {
                    max_steps: opt_u64(args, "max_steps")
                        .map_or(defaults.max_steps, |n| n as usize),
                    max_depth: opt_u64(args, "depth").map_or(defaults.max_depth, |d| d as u32),
                    ..defaults
                };
                let walk = lcw_query::walkthrough(g, id, &opts).ok_or_else(|| {
                    ToolError(json::error(
                        "external",
                        "symbol is external: no code to walk",
                    ))
                })?;
                if wants_json(args)? {
                    return Ok(lcw_agent::fit_json(budget, |l| json::walk(g, &walk, l)));
                }
                Ok(text_result(budget, walk.steps.len(), |l| {
                    text::format_walk(g, &walk, l)
                }))
            }
            "span" => {
                let id = find(g, req_str(args, "symbol")?)?;
                let s = lcw_query::span(g, id).ok_or_else(|| {
                    ToolError(json::error("no_span", "symbol has no source location"))
                })?;
                let code = opt_bool(args, "code")
                    .unwrap_or(false)
                    .then(|| json::span_code(&root, &s))
                    .flatten();
                Ok(json::span(&s, code.as_deref()))
            }
            "flow" => {
                let to_q = req_str(args, "to")?;
                let to = find_all(g, to_q)?;
                let max_paths = opt_u64(args, "max_paths").map_or(6, |n| n as usize).max(1);
                let max_depth = opt_u64(args, "max_depth").map_or(24, |n| n as u32);
                let snippets = opt_bool(args, "snippets").unwrap_or(false);
                let Some(from_q) = args.get("from").and_then(Value::as_str) else {
                    let all = opt_bool(args, "all_entries").unwrap_or(false);
                    let flows = lcw_query::flows_from_entries(g, &to, max_paths, max_depth, all);
                    if flows.is_empty() {
                        return Err(ToolError(json::error(
                            "no_path",
                            &json::no_entry_message(to_q, max_depth, "`from`", "`max_depth`"),
                        )));
                    }
                    return Ok(lcw_agent::fit_json(budget, |l| {
                        if all {
                            json::entry_flows(g, &flows, snippets, &root, l)
                        } else {
                            json::entry_flow(g, &flows[0], snippets, &root, l)
                        }
                    }));
                };
                let from = find_all(g, from_q)?;
                let fp = lcw_query::shortest_paths(g, &from, &to, max_paths, max_depth)
                    .ok_or_else(|| {
                        ToolError(json::error(
                            "no_path",
                            &format!(
                                "no call path from {from_q:?} to {to_q:?} within {max_depth} hops"
                            ),
                        ))
                    })?;
                Ok(lcw_agent::fit_json(budget, |l| {
                    json::flow(g, &fp, snippets, &root, l)
                }))
            }
            "outline" => {
                let mut outline = lcw_query::outline(g);
                if let Some(f) = args.get("filter").and_then(Value::as_str) {
                    outline = outline.prune(f);
                }
                let opts = json::OutlineOpts {
                    max_depth: opt_u64(args, "depth").map(|d| d as u32),
                    scopes_only: opt_bool(args, "scopes_only").unwrap_or(false),
                };
                Ok(lcw_agent::fit_json(budget, |l| {
                    json::outline(g, &outline, &opts, l)
                }))
            }
            "entries" => {
                let mut all = lcw_query::entry_points(g);
                if let Some(k) = args.get("kind").and_then(Value::as_str) {
                    let kind = parse_entry_kind(k).ok_or_else(|| {
                        ToolError(json::error(
                            "bad_argument",
                            "kind must be one of main, exported, public, root, test",
                        ))
                    })?;
                    all.retain(|e| e.kind == kind);
                }
                let reach = opt_bool(args, "reach").unwrap_or(false);
                let limit = opt_u64(args, "limit").map_or(40, |n| n as usize);
                Ok(lcw_agent::fit_json(budget, |l| {
                    let (rows, more) = json::rank_entries(g, all.clone(), reach, limit.min(l));
                    json::entries(g, &rows, more)
                }))
            }
            "search_symbol" => {
                let q = req_str(args, "query")?;
                let limit = opt_u64(args, "limit").map_or(20, |n| n as usize);
                Ok(lcw_agent::fit_json(budget, |l| {
                    json::search(g, q, limit.min(l))
                }))
            }
            "crates" => {
                let view = lcw_agent::crates::crate_view_of(repo, g).ok_or_else(|| {
                    ToolError(json::error(
                        "no_workspace",
                        "no Cargo workspace at this repo",
                    ))
                })?;
                Ok(lcw_agent::fit_json(budget, |l| {
                    lcw_agent::crates::crates_json(&view, l)
                }))
            }
            "cfg" => {
                let id = find(g, req_str(args, "symbol")?)?;
                let cf = lcw_agent::cfg::control_flow(repo, id)
                    .map_err(|e| ToolError(json::error(e.kind(), &e.message())))?;
                Ok(lcw_agent::cfg::control_flow_json_fit(g, id, &cf, budget))
            }
            "api" => {
                let modules = lcw_query::api_modules(g);
                let Some(query) = args.get("module").and_then(Value::as_str) else {
                    return Ok(serde_json::json!({ "schema": 1, "modules": modules }));
                };
                let module = query.replace('-', "_");
                let api = lcw_query::public_api(g, &module).ok_or_else(|| {
                    let (mut near, rest): (Vec<String>, Vec<String>) = modules
                        .iter()
                        .cloned()
                        .partition(|m| m.contains(module.as_str()));
                    near.extend(rest);
                    near.truncate(lcw_agent::MAX_CANDIDATES);
                    ToolError(json::api_not_found(query, &near))
                })?;
                let limit = opt_u64(args, "limit").map_or(60, |n| n as usize);
                Ok(lcw_agent::fit_json(budget, |l| {
                    json::public_api(g, &api, limit.min(l))
                }))
            }
            "advise" => {
                let dim = match args.get("dimension").and_then(Value::as_str) {
                    None => None,
                    Some(d) => lcw_agent::advise::Dimension::parse(d).ok_or_else(|| {
                        ToolError(json::error(
                            "bad_argument",
                            "dimension must be one of perf, composability, incrementality, scalability, all",
                        ))
                    })?,
                };
                let limit = opt_u64(args, "limit").map_or(25, |n| n as usize);
                let findings = lcw_agent::advise::advise_repo(repo, g, dim);
                let excluded = opt_bool(args, "exclude_tests").unwrap_or(false);
                Ok(lcw_agent::fit_json(budget, |l| {
                    let v = lcw_agent::advise::advise_json(&findings, excluded, limit.min(l));
                    lcw_agent::advise::hoist_kinds(v)
                }))
            }
            _ => unreachable!("checked against tool_list"),
        }
    }

    /// The loaded repo for `args.repo`, loading (or refreshing) as needed,
    /// and its graph with `exclude_tests` / `keep_examples` applied.
    fn repo(&mut self, args: &Value) -> Result<(&Repo, &CodeGraph), ToolError> {
        let path = req_str(args, "repo")?;
        let language =
            match args.get("language").and_then(Value::as_str) {
                Some(l) => Some(l.parse::<Language>().map_err(|e| {
                    ToolError(json::error("bad_argument", &format!("language: {e}")))
                })?),
                None => None,
            };
        let semantic = opt_bool(args, "semantic").unwrap_or(false);
        let root = PathBuf::from(path)
            .canonicalize()
            .map_err(|e| ToolError(json::error("bad_argument", &format!("repo {path:?}: {e}"))))?;
        let absolute = opt_bool(args, "absolute_paths").unwrap_or(false);
        let key: RepoKey = (root.clone(), language, semantic, absolute);
        let refresh = opt_bool(args, "refresh").unwrap_or(false);

        let stale = match self.repos.get_mut(&key) {
            None => true,
            Some(_) if refresh => true,
            Some(l) if l.checked.elapsed() < RECHECK_AFTER => false,
            Some(l) => {
                let stale = l
                    .repo
                    .engine()
                    .staleness(&l.repo.root)
                    .map_or(true, |s| s.is_some());
                l.checked = Instant::now();
                stale
            }
        };
        if stale {
            let opts = LoadOptions {
                config: None,
                semantic,
                language,
                use_cache: !refresh,
                paths: if absolute {
                    PathStyle::Absolute
                } else {
                    PathStyle::RepoRelative
                },
                exclude: Exclusions::none(),
            };
            let repo = lcw_agent::load(&root, &opts)?;
            self.repos.insert(
                key.clone(),
                Loaded {
                    repo,
                    filtered: HashMap::new(),
                    checked: Instant::now(),
                },
            );
        }
        let ex = if opt_bool(args, "exclude_tests").unwrap_or(false) {
            Exclusions::tests(opt_bool(args, "keep_examples").unwrap_or(false))
        } else {
            Exclusions::none()
        };
        let loaded = self.repos.get_mut(&key).expect("inserted above");
        if !ex.is_empty() && !loaded.filtered.contains_key(&ex) {
            let g = lcw_query::exclude(loaded.repo.graph.clone(), ex);
            loaded.filtered.insert(ex, g);
        }
        let loaded = &self.repos[&key];
        let graph = loaded.filtered.get(&ex).unwrap_or(&loaded.repo.graph);
        Ok((&loaded.repo, graph))
    }
}

/// `languages`: what the repo holds, supported or not. Needs no graph, so it
/// answers before (and without) any analysis.
fn languages_tool(args: &Value) -> ToolResult {
    let path = req_str(args, "repo")?;
    let root = PathBuf::from(path)
        .canonicalize()
        .map_err(|e| ToolError(json::error("bad_argument", &format!("repo {path:?}: {e}"))))?;
    let scan = lcw_engine::scan_languages(&root).map_err(anyhow::Error::from)?;
    let default = lcw_config::Config::resolve(None, &root).map_err(anyhow::Error::from)?;
    Ok(json::languages(
        &scan,
        default.adapter.language.cache_suffix(),
    ))
}

fn initialize(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "lcw-mcp", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Livewalk call-graph navigation. Call `languages` first when unsure the repo's language is supported (`supported: []` means read files instead). Prefer `span` (exact file:start-end of a definition) and `explain` (callers/callees with call sites) over reading whole files; use `impact` before changing a function, `walk` to follow a process end to end, `search_symbol` when unsure of a name, `crates` for the workspace's crate structure, `api` for what a crate or module exposes (start here in a facade crate), `advise` (with `exclude_tests: true`) for ranked improvement findings. Every tool takes `repo` (absolute path). `explain`, `callers`, `callees`, `impact` and `walk` answer in compact text; pass `format: \"json\"` only when you need fields. Other results, and errors, are schema-1 JSON. A list cut by the token budget ends in `+N more` in text and carries `<list>_more: N` in JSON (a cut `cfg` diagram carries `truncated` and `nodes_more`); pass `budget: 0` only when you need the whole result.",
    })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Resolve a symbol strictly: ambiguity and misses become tool errors that
/// list candidates.
fn find(g: &lcw_core::CodeGraph, q: &str) -> Result<NodeId, ToolError> {
    let l = lcw_query::lookup(g, q, lcw_agent::MAX_CANDIDATES);
    match l {
        Lookup::Found(id) => Ok(id),
        _ => Err(ToolError(
            json::lookup_error(g, q, &l).unwrap_or(Value::Null),
        )),
    }
}

/// Resolve a symbol to every match (flow endpoints are sets); a miss lists
/// fuzzy candidates.
fn find_all(g: &lcw_core::CodeGraph, q: &str) -> Result<Vec<NodeId>, ToolError> {
    let hits = lcw_query::resolve(g, q);
    if !hits.is_empty() {
        return Ok(hits);
    }
    let l = Lookup::NotFound(lcw_query::suggest(g, q, lcw_agent::MAX_CANDIDATES));
    Err(ToolError(
        json::lookup_error(g, q, &l).unwrap_or(Value::Null),
    ))
}

fn parse_entry_kind(s: &str) -> Option<EntryKind> {
    Some(match s {
        "main" => EntryKind::Main,
        "exported" => EntryKind::Exported,
        "public" => EntryKind::PublicRoot,
        "root" => EntryKind::Root,
        "test" => EntryKind::Test,
        _ => return None,
    })
}

/// The `format` argument of the tools that can answer as text: `true` for
/// `"json"`. Text is the default because it is the smaller answer.
fn wants_json(args: &Value) -> Result<bool, ToolError> {
    match args.get("format").map(Value::as_str) {
        None => Ok(false),
        Some(Some("text")) => Ok(false),
        Some(Some("json")) => Ok(true),
        Some(_) => Err(ToolError(json::error(
            "bad_argument",
            "format must be \"text\" or \"json\"",
        ))),
    }
}

/// A text result cut to the token budget, starting at `longest` list entries.
fn text_result(
    budget: Option<usize>,
    longest: usize,
    render: impl FnMut(usize) -> String,
) -> Value {
    Value::String(lcw_agent::fit_text(budget, longest, render))
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| {
        ToolError(json::error(
            "bad_argument",
            &format!("missing string argument `{key}`"),
        ))
    })
}

fn opt_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

/// Tool definitions: name, description and JSON Schema for the arguments.
fn tool_list() -> Vec<Value> {
    let common = json!({
        "repo": { "type": "string", "description": "Absolute path to the repository root." },
        "language": { "type": "string", "enum": ["rust", "typescript", "python", "go", "cpp"], "description": "Source language (default: livewalk.toml, else rust)." },
        "budget": { "type": "integer", "minimum": 0, "description": "Approximate max tokens for the result (default 4000, 0 = unlimited). Cut lists end in `+N more` (JSON: `<list>_more`)." },
        "refresh": { "type": "boolean", "description": "Force a re-analysis instead of using the cached graph." },
        "absolute_paths": { "type": "boolean", "description": "Return absolute file paths instead of paths relative to `repo`." },
        "exclude_tests": { "type": "boolean", "description": "Leave out test code (#[test], #[cfg(test)], tests/, test_*.py, *_test.go, *.test.ts) and, unless `keep_examples`, examples/ and benches/." },
        "keep_examples": { "type": "boolean", "description": "With `exclude_tests`, keep examples/ and benches/." },
    });
    let symbol = json!({ "type": "string", "description": "Symbol: a qualified name or a unique part of one (e.g. `Engine::analyze`). Ambiguous or unknown names return candidates." });
    let format = json!({ "type": "string", "enum": ["text", "json"], "description": "Default `text` (smaller); `json` for fields." });
    let tool = |name: &str, desc: &str, extra: Value, required: &[&str]| -> Value {
        let mut props = common.as_object().cloned().unwrap_or_default();
        if let Value::Object(m) = extra {
            props.extend(m);
        }
        let mut req = vec!["repo"];
        req.extend_from_slice(required);
        json!({
            "name": name,
            "description": desc,
            "inputSchema": { "type": "object", "properties": props, "required": req },
        })
    };
    vec![
        json!({
            "name": "languages",
            "description": "Call this first: does `lcw` understand this repo? Returns `supported` (languages with files), `unsupported` (source extensions with no adapter, e.g. java) and `default`. `supported: []` means do not use the other tools here, read files and grep instead. When another tool finds no files for its language it answers the `unsupported_language` error with the same lists.",
            "inputSchema": {
                "type": "object",
                "properties": { "repo": { "type": "string", "description": "Absolute path to the repository root." } },
                "required": ["repo"],
            },
        }),
        tool(
            "explain",
            "One symbol's card: definition location and span, metrics, direct callers and callees with call sites.",
            json!({ "symbol": symbol, "format": format, "limit": { "type": "integer", "minimum": 1, "description": "Max callers/callees per side." }, "external": { "type": "boolean", "description": "List external/unresolved callees too (otherwise only counted in `callees_external`)." } }),
            &["symbol"],
        ),
        tool(
            "callers",
            "Who calls this symbol: a caller tree (default depth 1) with the call-site file:line of each call.",
            json!({ "symbol": symbol, "format": format, "depth": { "type": "integer", "minimum": 1 }, "width": { "type": "integer", "minimum": 1, "description": "Max children per node." } }),
            &["symbol"],
        ),
        tool(
            "callees",
            "What this symbol calls, in call order: a callee tree (default depth 3) with call sites.",
            json!({ "symbol": symbol, "format": format, "depth": { "type": "integer", "minimum": 1 }, "width": { "type": "integer", "minimum": 1 }, "external": { "type": "boolean", "description": "Include external/unresolved targets." } }),
            &["symbol"],
        ),
        tool(
            "impact",
            "Blast radius before a change: transitive callers up to `depth` (default 3) with counts per depth, files touched, entry points reached, and file:line + call site per caller.",
            json!({ "symbol": symbol, "format": format, "depth": { "type": "integer", "minimum": 1 } }),
            &["symbol"],
        ),
        tool(
            "walk",
            "Guided walkthrough from a symbol: the route the code runs as ordered steps, one per function in call order, indented by depth, with definition and call site; repeats and trivial leaves are folded into the caller. `max_steps` defaults to 40. With `format: json`: `steps` with `at`, `depth`, `parent`, `site`, `folded`, `folded_external`, and `cut`. Read a process end to end, then `span` the steps you need.",
            json!({ "symbol": symbol, "format": format, "max_steps": { "type": "integer", "minimum": 1 }, "depth": { "type": "integer", "minimum": 1, "description": "Call levels to follow (default 6)." } }),
            &["symbol"],
        ),
        tool(
            "span",
            "Exact definition range `file:start-end` (attributes/docs included) so you can read or edit only those lines; `code: true` returns the body.",
            json!({ "symbol": symbol, "code": { "type": "boolean" } }),
            &["symbol"],
        ),
        tool(
            "flow",
            "Shortest call path(s) from an entry to a target symbol; `snippets: true` adds each hop's code. Without `from`, every entry point is tried (program mains, then exports, spawned threads, uncalled roots such as handlers/API, then tests): the result names the `source` used and its `entry_kind`, and `test_only: true` when only tests reach the target.",
            json!({
                "to": { "type": "string", "description": "Target symbol." },
                "from": { "type": "string", "description": "Start symbol (default: the best entry point that reaches `to`)." },
                "all_entries": { "type": "boolean", "description": "Without `from`: one shortest path per entry point that reaches `to` (`flows`), best first." },
                "max_paths": { "type": "integer", "minimum": 1 },
                "max_depth": { "type": "integer", "minimum": 1 },
                "snippets": { "type": "boolean" },
            }),
            &["to"],
        ),
        tool(
            "outline",
            "Code hierarchy crate > module > type > function with locations and complexity.",
            json!({
                "filter": { "type": "string", "description": "Keep functions whose qualified name contains this." },
                "depth": { "type": "integer", "minimum": 0, "description": "Collapse scopes at this depth (0 = crates)." },
                "scopes_only": { "type": "boolean" },
            }),
            &[],
        ),
        tool(
            "entries",
            "Entry points: main, foreign-ABI exports, uncalled public API, private roots, tests.",
            json!({
                "kind": { "type": "string", "enum": ["main", "exported", "public", "root", "test"] },
                "reach": { "type": "boolean", "description": "Count reachable functions for every entry." },
                "limit": { "type": "integer", "minimum": 1, "description": "Max entries per kind (default 40)." },
            }),
            &[],
        ),
        tool(
            "search_symbol",
            "Find symbols by name (substring, best first; fuzzy suggestions when nothing matches).",
            json!({ "query": { "type": "string" }, "limit": { "type": "integer", "minimum": 1 } }),
            &["query"],
        ),
        tool(
            "crates",
            "Rust workspace crate view: per-crate lines/functions, deps, cross-crate call counts, rebuild blast radius (`rebuild` = crates recompiled when it changes), dependency `depth`, the `critical_path`, and crates no shipped binary builds (`not_shipped`, usage `dev_only` = only tests/examples).",
            json!({}),
            &[],
        ),
        tool(
            "cfg",
            "Control flow of one function (Rust): boxes (entry, exit, block, branch, loop, return, panic) with `lines`, a `label` (condition, pattern, value), the `calls` in each block and their graph `callees`, and arrows (next, true, false, arm, back, break, continue, error for `?`). Read a function's paths without reading the whole body.",
            json!({ "symbol": { "type": "string" } }),
            &["symbol"],
        ),
        tool(
            "api",
            "A module's public API: its own public functions and types plus what it re-exports with `pub use`, each with kind (function/type/module/item), path, function count, `at` and the `via` pub use line. Where to start in a facade crate whose lib.rs has no functions. Without `module`, lists the modules.",
            json!({
                "module": { "type": "string", "description": "Module path, e.g. `garust_core` or `garust_core::pga` (a crate name's `-` is fine)." },
                "limit": { "type": "integer", "minimum": 1, "description": "Max names (default 60)." },
            }),
            &[],
        ),
        tool(
            "advise",
            "Ranked improvement findings (P0 first), each with dimension, `at` file:line, evidence numbers; why and fix are listed once per `kind` under `kinds`: async fns blocking on sync I/O (aggregated per crate), N+1 I/O in loops, I/O hot paths, god types, oversized files, crate rebuild blast radius, crates no binary ships, cross-module cycles, missing timeouts / limits. Use with `exclude_tests: true`.",
            json!({
                "dimension": { "type": "string", "enum": ["perf", "composability", "incrementality", "scalability", "all"] },
                "limit": { "type": "integer", "minimum": 1, "description": "Max findings (default 25)." },
            }),
            &[],
        ),
    ]
}
