//! Smoke tests for the agent-facing commands, run against the built `lcw`
//! binary on a tiny fixture repo with an isolated cache home.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

struct Fixture {
    base: PathBuf,
    repo: PathBuf,
    cache: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base =
            std::env::temp_dir().join(format!("lcw-cli-{tag}-{}-{nanos}", std::process::id()));
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let mut src = String::from("/// Adds one.\npub fn inc(x: i32) -> i32 {\n    hub(x) + 1\n}\n\nfn hub(x: i32) -> i32 {\n    x\n}\n");
        for i in 0..30 {
            src.push_str(&format!(
                "\npub fn caller{i}() -> i32 {{\n    hub({i})\n}}\n"
            ));
        }
        src.push_str("\npub mod a { pub fn new() {} }\npub mod b { pub fn new() {} }\n");
        std::fs::write(repo.join("src/lib.rs"), src).unwrap();
        let cache = base.join("cache");
        Fixture { base, repo, cache }
    }

    fn lcw(&self, args: &[&str]) -> Output {
        self.lcw_in(&self.repo, args)
    }

    fn lcw_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lcw"))
            .args(args)
            .current_dir(cwd)
            .env("LIVEWALK_CACHE_HOME", &self.cache)
            .output()
            .expect("run lcw")
    }

    fn json(&self, args: &[&str]) -> (Value, i32) {
        let out = self.lcw(args);
        let v = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
        (v, out.status.code().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn span_prints_exact_range_and_code() {
    let f = Fixture::new("span");
    let o = f.lcw(&["span", "inc"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o), "src/lib.rs:1-4\n");

    let o = f.lcw(&["span", "inc", "--code"]);
    assert_eq!(
        stdout(&o),
        "/// Adds one.\npub fn inc(x: i32) -> i32 {\n    hub(x) + 1\n}\n"
    );

    let (v, code) = f.json(&["span", "hub", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], 1);
    assert_eq!(v["span"], "src/lib.rs:6-8");
}

#[test]
fn paths_are_repo_relative_from_any_cwd() {
    let f = Fixture::new("paths");
    let repo = f.repo.to_string_lossy().into_owned();
    let elsewhere = f.base.clone();

    let o = f.lcw_in(&elsewhere, &["span", "inc", "--path", &repo]);
    assert!(o.status.success());
    assert_eq!(stdout(&o), "src/lib.rs:1-4\n");

    let o = f.lcw_in(&elsewhere, &["span", "inc", "--code", "--path", &repo]);
    assert!(stdout(&o).starts_with("/// Adds one.\n"), "{}", stdout(&o));

    let o = f.lcw_in(&elsewhere, &["explain", "hub", "--path", &repo]);
    assert!(
        stdout(&o).contains("where:   src/lib.rs:6"),
        "{}",
        stdout(&o)
    );

    let out = f.lcw_in(&elsewhere, &["impact", "hub", "--json", "--path", &repo]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["symbol"]["at"], "src/lib.rs:6");
    assert!(v["callers"][0]["site"]
        .as_str()
        .unwrap()
        .starts_with("src/lib.rs:"));

    let o = f.lcw_in(
        &elsewhere,
        &["span", "inc", "--absolute-paths", "--path", &repo],
    );
    let canon = f.repo.canonicalize().unwrap();
    assert_eq!(
        stdout(&o),
        format!(
            "{}:1-4\n",
            lcw_core::display_path(&canon.join("src").join("lib.rs"))
        )
    );
}

#[test]
fn flow_snippets_are_text_unless_json() {
    let f = Fixture::new("flow");
    let o = f.lcw(&["flow", "hub", "--from", "inc", "--snippets"]);
    assert!(o.status.success());
    let text = stdout(&o);
    assert!(text.starts_with("flow: "), "{text}");
    assert!(text.contains("repo::inc   [src/lib.rs:1]"), "{text}");
    assert!(text.contains(" 3 |     hub(x) + 1\n"), "{text}");
    assert!(text.contains(" 6 | fn hub(x: i32) -> i32 {\n"), "{text}");

    let (v, code) = f.json(&["flow", "hub", "--from", "inc", "--snippets", "--json"]);
    assert_eq!(code, 0);
    assert!(v["paths"][0][1]["code"]
        .as_str()
        .unwrap()
        .starts_with("fn hub"));
}

#[test]
fn flow_without_from_tries_every_entry_and_says_which() {
    let f = Fixture::new("flow-auto");
    // Two binaries' mains, only one of which reaches `hub`; a function only a
    // test reaches; and a cycle nothing reaches.
    std::fs::write(
        f.repo.join("src/lib.rs"),
        "pub fn inc(x: i32) -> i32 {\n    hub(x) + 1\n}\n\nfn hub(x: i32) -> i32 {\n    x\n}\n\n\
         pub mod tool {\n    pub fn main() {\n        helper();\n    }\n    fn helper() {}\n}\n\n\
         pub mod app {\n    pub fn main() {\n        crate::inc(1);\n    }\n}\n\n\
         fn only_tested() {}\n\n\
         fn ping() {\n    pong();\n}\n\nfn pong() {\n    ping();\n}\n\n\
         #[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        super::only_tested();\n    }\n}\n",
    )
    .unwrap();

    let o = f.lcw(&["flow", "hub"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = stdout(&o);
    assert!(text.starts_with("entry: repo::app::main"), "{text}");
    assert!(
        text.contains("program entry; picked automatically"),
        "{text}"
    );
    assert!(
        text.contains("flow: repo::app::main  →  repo::hub"),
        "{text}"
    );

    let (v, code) = f.json(&["flow", "hub", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["source"], "repo::app::main");
    assert_eq!(v["entry_kind"], "program");
    assert!(v.get("test_only").is_none());

    let o = f.lcw(&["flow", "only_tested"]);
    assert!(o.status.success());
    let text = stdout(&o);
    assert!(text.contains("TEST-ONLY entry"), "{text}");
    assert!(text.contains("test-only: no program main"), "{text}");
    assert!(text.contains("repo::tests::t"), "{text}");
    let (v, _) = f.json(&["flow", "only_tested", "--json"]);
    assert_eq!(v["test_only"], true);
    assert_eq!(v["entry_kind"], "test");

    let (v, _) = f.json(&["flow", "hub", "--all-entries", "--json"]);
    let sources: Vec<&str> = v["flows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["source"].as_str().unwrap())
        .collect();
    assert_eq!(sources[0], "repo::app::main");
    assert!(!sources.contains(&"repo::tool::main"), "{sources:?}");

    let o = f.lcw(&["flow", "ping"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no entry point"), "{err}");
    assert!(err.contains("lcw impact ping"), "{err}");
}

#[test]
fn impact_callers_and_budget() {
    let f = Fixture::new("impact");
    let (v, _) = f.json(&["impact", "hub", "--json"]);
    assert_eq!(v["schema"], 1);
    assert_eq!(v["total_callers"], 31);
    assert_eq!(v["by_depth"][0], 31);
    assert!(v["callers"][0]["site"]
        .as_str()
        .unwrap()
        .starts_with("src/lib.rs:"));

    let (v, _) = f.json(&["callers", "hub", "--json"]);
    assert_eq!(v["direction"], "callers");
    assert_eq!(v["tree"]["children"].as_array().unwrap().len(), 31);

    // A tight budget cuts the list and says how much was dropped.
    let (v, _) = f.json(&["--budget", "200", "explain", "hub", "--json"]);
    let kept = v["callers"].as_array().unwrap().len();
    assert!(kept < 31);
    assert_eq!(v["callers_more"].as_u64().unwrap() as usize, 31 - kept);

    let o = f.lcw(&["--budget", "100", "impact", "hub"]);
    assert!(stdout(&o).contains("more"), "{}", stdout(&o));
}

#[test]
fn exclude_tests_drops_test_callers() {
    let f = Fixture::new("exclude");
    std::fs::write(
        f.repo.join("src/checks.rs"),
        "#[cfg(test)]\nmod t {\n    #[test]\n    fn hub_works() {\n        crate::hub(1);\n    }\n}\n",
    )
    .unwrap();
    let (v, _) = f.json(&["impact", "hub", "--json"]);
    assert_eq!(v["total_callers"], 32);
    let (v, _) = f.json(&["impact", "hub", "--json", "--exclude-tests"]);
    assert_eq!(v["total_callers"], 31);

    let o = f.lcw(&["analyze", ".", "--exclude-tests", "--top", "40"]);
    assert!(o.status.success());
    assert!(!stdout(&o).contains("hub_works"), "{}", stdout(&o));
}

#[test]
fn crates_reports_the_workspace_graph() {
    let f = Fixture::new("crates");
    let w = &f.repo;
    let write = |rel: &str, body: &str| {
        let p = w.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    std::fs::remove_dir_all(w.join("src")).unwrap();
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"core\", \"spike\"]\n",
    );
    write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\n\n[dependencies]\ncore = { path = \"../core\" }\n",
    );
    write("app/src/main.rs", "fn main() {\n    core::load();\n}\n");
    write("core/Cargo.toml", "[package]\nname = \"core\"\n");
    write("core/src/lib.rs", "pub fn load() {}\n");
    write("spike/Cargo.toml", "[package]\nname = \"spike\"\n");
    write("spike/src/lib.rs", "pub fn try_it() {}\n");
    write(
        "spike/examples/demo.rs",
        "fn main() {\n    spike::try_it();\n}\n",
    );

    let (v, code) = f.json(&["crates", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["schema"], 1);
    assert_eq!(v["critical_path"], serde_json::json!(["app", "core"]));
    assert_eq!(v["calls"][0]["from"], "app");
    assert_eq!(v["calls"][0]["to"], "core");
    let core = v["crates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "core")
        .unwrap();
    assert_eq!(core["rebuild"], 1);
    assert_eq!(core["usage"], "shipped");
    assert_eq!(
        v["not_shipped"],
        serde_json::json!([{ "name": "spike", "usage": "dev_only" }])
    );
}

#[test]
fn advise_ranks_located_findings() {
    let f = Fixture::new("advise");
    std::fs::write(
        f.repo.join("src/io.rs"),
        "pub async fn handler() -> String {\n    std::fs::read_to_string(\"x\").unwrap()\n}\n\npub fn load_all(ids: Vec<u32>) {\n    for id in ids {\n        std::fs::read(id.to_string()).unwrap();\n    }\n}\n",
    )
    .unwrap();
    let (v, code) = f.json(&["advise", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["schema"], 1);
    let findings = v["findings"].as_array().unwrap();
    let first = &findings[0];
    assert_eq!(first["priority"], "P0", "{v}");
    assert_eq!(first["kind"], "async_blocking");
    assert_eq!(first["at"], "src/io.rs:2");
    let n1 = findings.iter().find(|x| x["kind"] == "n_plus_one").unwrap();
    assert_eq!(n1["priority"], "P1");
    assert_eq!(n1["at"], "src/io.rs:7");

    let (v, _) = f.json(&["advise", "--json", "--dimension", "scalability"]);
    assert!(v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["dimension"] == "scalability"));

    let o = f.lcw(&["advise"]);
    assert!(stdout(&o).contains("P0 perf"), "{}", stdout(&o));
}

#[test]
fn api_lists_a_crates_re_exports_and_rejects_unknown_modules() {
    let f = Fixture::new("api");
    let geo = f.repo.join("crates/geo/src");
    std::fs::create_dir_all(&geo).unwrap();
    std::fs::write(
        geo.join("lib.rs"),
        "pub mod motor;\npub use motor::Motor;\n",
    )
    .unwrap();
    std::fs::write(
        geo.join("motor.rs"),
        "pub struct Motor;\nimpl Motor {\n    pub fn identity() -> Self { Motor }\n}\n",
    )
    .unwrap();

    let (v, code) = f.json(&["api", "geo", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["module"], "geo");
    let motor = &v["items"][0];
    assert_eq!(motor["name"], "Motor", "{v}");
    assert_eq!(motor["kind"], "type");
    assert_eq!(motor["path"], "geo::motor::Motor");
    assert_eq!(motor["functions"], 1);
    assert_eq!(motor["at"], "crates/geo/src/motor.rs:3");
    assert_eq!(motor["via"], "crates/geo/src/lib.rs:2");

    let (v, code) = f.json(&["api", "--json"]);
    assert_eq!(code, 0);
    assert!(
        v["modules"].as_array().unwrap().iter().any(|m| m == "geo"),
        "{v}"
    );

    let (v, code) = f.json(&["api", "nope", "--json"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"], "not_found");
    assert!(
        v["modules"].as_array().unwrap().iter().any(|m| m == "geo"),
        "{v}"
    );

    let o = f.lcw(&["api", "geo"]);
    assert!(stdout(&o).contains("type     Motor"), "{}", stdout(&o));
}

#[test]
fn ambiguous_and_unknown_symbols_list_candidates_and_exit_2() {
    let f = Fixture::new("lookup");
    let (v, code) = f.json(&["explain", "new", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(v["error"], "ambiguous");
    assert_eq!(v["candidates"].as_array().unwrap().len(), 2);

    let (v, code) = f.json(&["span", "hbu", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(v["error"], "not_found");
    assert!(v["candidates"][0]["qualified_name"]
        .as_str()
        .unwrap()
        .ends_with("hub"));

    let o = f.lcw(&["impact", "new"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stdout(&o).contains("is ambiguous"));
}

#[test]
fn queries_reuse_a_fresh_cache_and_reanalyze_when_stale() {
    let f = Fixture::new("cache");
    let first = f.lcw(&["span", "hub"]);
    assert!(first.status.success());
    assert!(
        first.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let warm = f.lcw(&["span", "hub"]);
    assert!(warm.stderr.is_empty());
    assert_eq!(warm.stdout, first.stdout);

    touch_future(&f.repo.join("src/lib.rs"));
    let stale = f.lcw(&["span", "hub"]);
    assert!(String::from_utf8_lossy(&stale.stderr).contains("note: re-analyzed"));
    assert_eq!(stale.stdout, first.stdout);

    let forced = f.lcw(&["span", "hub", "--no-cache"]);
    assert!(forced.stderr.is_empty());
}

fn touch_future(p: &Path) {
    let file = std::fs::File::options().write(true).open(p).unwrap();
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
        .unwrap();
}

#[test]
fn symbols_lists_a_files_definitions_with_fan_in() {
    let f = Fixture::new("symbols");
    let (v, code) = f.json(&["symbols", "src/lib.rs", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["schema"], 1);
    assert_eq!(v["file"], "src/lib.rs");
    let syms = v["symbols"].as_array().unwrap();
    assert_eq!(syms[0]["name"], "inc");
    assert_eq!(syms[0]["start_line"], 1);
    assert_eq!(syms[1]["name"], "hub");
    assert_eq!(syms[1]["fan_in"], 31);
    let lines: Vec<u64> = syms
        .iter()
        .map(|s| s["start_line"].as_u64().unwrap())
        .collect();
    assert!(lines.windows(2).all(|w| w[0] <= w[1]), "{lines:?}");

    let abs = f.repo.join("src/lib.rs").canonicalize().unwrap();
    let (by_abs, _) = f.json(&["symbols", abs.to_str().unwrap(), "--json"]);
    assert_eq!(by_abs["symbols"], v["symbols"]);
    let (none, code) = f.json(&["symbols", "src/missing.rs", "--json"]);
    assert_eq!(code, 0);
    assert!(none["symbols"].as_array().unwrap().is_empty());
}

#[test]
fn view_data_emits_a_laid_out_graph_view() {
    let f = Fixture::new("viewdata");
    let out = f.lcw(&["view-data", "--json", "--progress"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let nodes = v["report"]["graph"]["nodes"].as_array().unwrap().len();
    assert!(nodes >= 33, "{nodes}");
    assert_eq!(v["positions"].as_array().unwrap().len(), nodes);
    assert!(!v["groups"].as_array().unwrap().is_empty());
    let root = f.repo.canonicalize().unwrap();
    assert_eq!(v["repo_root"], root.to_string_lossy().as_ref());
    let progress: Vec<Value> = String::from_utf8_lossy(&out.stderr)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(progress.last().unwrap()["phase"], "done");

    let cached = f.lcw(&["view-data", "--json", "--cached"]);
    assert!(cached.status.success());
    let c: Value = serde_json::from_slice(&cached.stdout).unwrap();
    assert_eq!(
        c["report"]["graph"]["nodes"].as_array().unwrap().len(),
        nodes
    );

    let summary = stdout(&f.lcw(&["view-data"]));
    assert!(summary.contains(&format!("{nodes} nodes")), "{summary}");
}

#[test]
fn cfg_draws_a_functions_paths_and_links_its_calls() {
    let f = Fixture::new("cfg");
    std::fs::write(
        f.repo.join("src/flow.rs"),
        "pub fn pick(x: i32) -> i32 {\n    if x > 0 {\n        return super::hub(x);\n    }\n    0\n}\n",
    )
    .unwrap();
    let (v, code) = f.json(&["cfg", "flow::pick", "--json"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["at"], "src/flow.rs:1-6");
    let kinds: Vec<&str> = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["entry", "exit", "branch", "return", "block"]);
    assert_eq!(v["nodes"][2]["label"], "if x > 0");
    assert_eq!(v["nodes"][3]["lines"], serde_json::json!([3, 3]));
    assert!(
        v["nodes"][3]["callees"][0]["qualified_name"]
            .as_str()
            .unwrap()
            .ends_with("::hub"),
        "{v}"
    );
    let edge = |from: u64, kind: &str| {
        v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == from && e["kind"] == kind)
    };
    assert!(
        edge(2, "true") && edge(2, "false") && edge(3, "next"),
        "{v}"
    );

    let text = stdout(&f.lcw(&["cfg", "flow::pick"]));
    assert!(
        text.contains("5 boxes") && text.contains("if x > 0"),
        "{text}"
    );

    // An unknown function lists candidates and exits 2, as `explain` does.
    let (v, code) = f.json(&["cfg", "no_such_fn", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(v["error"], "not_found");
}

#[test]
fn cfg_says_when_a_language_has_no_builder_yet() {
    let f = Fixture::new("cfgpy");
    std::fs::write(
        f.repo.join("app.py"),
        "def main():\n    if True:\n        return 1\n",
    )
    .unwrap();
    let (v, code) = f.json(&["cfg", "main", "--json", "--language", "python"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["error"], "unavailable");
    assert!(v["message"].as_str().unwrap().contains("python"), "{v}");
}

#[test]
fn an_unreadable_saved_graph_is_never_fresh_and_cached_loads_reparse() {
    // A store lcw cannot read (an older store format, or a damaged file) was
    // reported `fresh` by `graph --json` on file times alone, so the editor
    // asked for a cached load, which then failed with the store error.
    let f = Fixture::new("badstore");
    let root = f.repo.canonicalize().unwrap();
    let root = root.to_string_lossy().into_owned();
    let out = f.lcw(&["view-data", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let nodes = v["report"]["graph"]["nodes"].as_array().unwrap().len();

    let (info, code) = f.json(&["graph", "--json", "--", &root]);
    assert_eq!(code, 0);
    assert_eq!(info["fresh"], true, "{info}");
    let store = info["store"].as_str().unwrap().to_string();
    std::fs::write(&store, b"not a graph store").unwrap();

    let (info, _) = f.json(&["graph", "--json", "--", &root]);
    assert_eq!(info["exists"], true, "{info}");
    assert_eq!(info["fresh"], false, "{info}");

    let cached = f.lcw(&["view-data", "--json", "--cached", "--", &root]);
    assert!(
        cached.status.success(),
        "{}",
        String::from_utf8_lossy(&cached.stderr)
    );
    let c: Value = serde_json::from_slice(&cached.stdout).unwrap();
    assert_eq!(
        c["report"]["graph"]["nodes"].as_array().unwrap().len(),
        nodes
    );
    // The re-analysis rewrote the store, so the next check is fresh again.
    let (info, _) = f.json(&["graph", "--json", "--", &root]);
    assert_eq!(info["fresh"], true, "{info}");
}

#[test]
fn snippet_languages_and_explain_prompt() {
    let f = Fixture::new("hostcmds");
    let root = f.repo.to_string_lossy().into_owned();
    let (v, code) = f.json(&[
        "snippet",
        "src/lib.rs",
        "6",
        "8",
        "--repo-root",
        &root,
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(v["highlight_start"], 6);
    assert_eq!(v["highlight_end"], 8);
    let line6 = v["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["number"] == 6)
        .unwrap();
    assert_eq!(line6["text"], "fn hub(x: i32) -> i32 {");
    let missing = f.lcw(&["snippet", "nope.rs", "1", "1", "--repo-root", &root]);
    assert!(!missing.status.success());

    let (langs, _) = f.json(&["languages", "--choices"]);
    assert_eq!(langs[0]["id"], "rust");
    let (langs, code) = f.json(&["languages", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(langs["supported"][0]["id"], "rust");
    assert_eq!(langs["default"], "rust");

    let ctx = r#"{"qualifiedName":"a::run","kind":"function","file":"src/a.rs","startLine":3,"endLine":9,
        "metrics":{"cyclomatic":2,"lines_of_code":7,"parameters":0,"max_nesting":1,"allocations":0},
        "fanIn":1,"fanOut":0,"callers":["a::main"],"callees":[],"source":"fn run() {}"}"#;
    let ctx_file = f.base.join("ctx.json");
    std::fs::write(&ctx_file, ctx).unwrap();
    let (p, code) = f.json(&[
        "explain-prompt",
        "--json",
        "--context",
        ctx_file.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    assert!(p["system"].as_str().unwrap().contains("call-graph"));
    let prompt = p["prompt"].as_str().unwrap();
    assert!(prompt.contains("Location: src/a.rs:3-9"), "{prompt}");
    assert!(prompt.contains("- a::main"));
}

/// A repo whose only source is Java: `lcw` must say so (exit 3), never claim
/// its default language, and tell a query's "nothing to analyze" apart from a
/// missing symbol (exit 2) or any other failure (exit 1).
#[test]
fn java_only_repo_is_reported_unsupported_with_exit_3() {
    let f = Fixture::new("javaonly");
    std::fs::remove_file(f.repo.join("src/lib.rs")).unwrap();
    std::fs::write(f.repo.join("src/A.java"), "class A {}").unwrap();

    let (v, code) = f.json(&["languages", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["supported"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(v["unsupported"][0]["ext"], "java");
    assert_eq!(v["unsupported"][0]["files"], 1);

    // Plain output prints nothing: no fake default.
    let o = f.lcw(&["languages"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o), "");

    let o = f.lcw(&["languages", "--check"]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(stdout(&o), "supported: none; unsupported: java (1 file)\n");

    let o = f.lcw(&["span", "A"]);
    assert_eq!(o.status.code(), Some(3));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("java (1 file)"), "{err}");
    assert!(err.contains("normal flow"), "{err}");
}

#[test]
fn mixed_repo_is_supported_and_names_the_uncovered_part() {
    let f = Fixture::new("mixed");
    std::fs::write(f.repo.join("src/A.java"), "class A {}").unwrap();

    let (v, code) = f.json(&["languages", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["supported"][0]["id"], "rust");
    assert_eq!(v["unsupported"][0]["ext"], "java");

    let o = f.lcw(&["languages", "--check"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).starts_with("supported: rust (1 file); unsupported: java (1 file)"));

    // An unknown symbol is still exit 2, not 3.
    let o = f.lcw(&["span", "nope_nothing"]);
    assert_eq!(o.status.code(), Some(2));

    // Asking for a language the repo lacks names what is there.
    let o = f.lcw(&["span", "inc", "--language", "go"]);
    assert_eq!(o.status.code(), Some(3));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("rust (1 file)"), "{err}");
    assert!(err.contains("--language"), "{err}");
}

/// `n` one-line functions spread over modules, so a bare `outline` is far
/// above the default cap.
fn write_big_module(f: &Fixture, n: usize) {
    let mut src = String::new();
    for i in 0..n {
        src.push_str(&format!("pub mod m{i} {{ pub fn f{i}() {{}} }}\n"));
    }
    std::fs::write(f.repo.join("src/big.rs"), src).unwrap();
}

#[test]
fn outline_and_entries_are_capped_when_piped_and_budget_zero_lifts_it() {
    let f = Fixture::new("cap");
    write_big_module(&f, 400);

    // The harness captures stdout, so it is not a terminal: the default cap applies.
    let capped = stdout(&f.lcw(&["outline"]));
    assert!(capped.len() < 8 * 1024, "{} bytes", capped.len());
    assert!(
        capped.contains("more line(s) collapsed by the token budget"),
        "{capped}"
    );

    let whole = stdout(&f.lcw(&["outline", "--budget", "0"]));
    assert!(whole.len() > 16 * 1024, "{} bytes", whole.len());
    assert!(!whole.contains("collapsed by the token budget"));

    // An explicit budget still wins over the default.
    let tiny = stdout(&f.lcw(&["outline", "--budget", "100"]));
    assert!(
        tiny.len() < capped.len(),
        "{} vs {}",
        tiny.len(),
        capped.len()
    );
}
