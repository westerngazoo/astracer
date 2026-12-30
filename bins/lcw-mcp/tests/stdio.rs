//! End-to-end: spawn `lcw-mcp`, speak newline-delimited JSON-RPC over stdio
//! against a tiny fixture repo, and check the protocol and tool results.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};

fn fixture() -> (std::path::PathBuf, std::path::PathBuf) {
    // Tests run in parallel and the clock can hand two of them the same
    // timestamp, so a counter keeps their directories apart.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("lcw-mcp-test-{}-{nanos}-{n}", std::process::id());
    let base = std::env::temp_dir().join(name);
    let repo = base.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/lib.rs"),
        "/// Adds one.\npub fn inc(x: i32) -> i32 {\n    helper(x) + 1\n}\n\nfn helper(x: i32) -> i32 {\n    x\n}\n\npub fn twice(x: i32) -> i32 {\n    inc(inc(x))\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks() {\n        super::helper(1);\n    }\n}\n",
    )
    .unwrap();
    (repo, base.join("cache"))
}

/// Send `msgs` to a fresh `lcw-mcp` (one per line), close stdin and return
/// every reply line.
fn exchange(cache: &std::path::Path, msgs: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lcw-mcp"))
        .env("LIVEWALK_CACHE_HOME", cache)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lcw-mcp");
    {
        let stdin = child.stdin.as_mut().unwrap();
        for m in msgs {
            writeln!(stdin, "{m}").unwrap();
        }
    }
    drop(child.stdin.take());
    let replies = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    assert!(child.wait().unwrap().success());
    replies
}

fn call(id: u64, name: &str, args: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } })
}

/// The parsed JSON text of tool reply `id`, and its `isError` flag.
fn tool_json(replies: &[Value], id: u64) -> (Value, bool) {
    let r = &replies.iter().find(|r| r["id"] == id).unwrap()["result"];
    let text = r["content"][0]["text"].as_str().unwrap();
    (
        serde_json::from_str(text).unwrap(),
        r["isError"].as_bool().unwrap(),
    )
}

#[test]
fn initialize_list_and_call_tools_over_stdio() {
    let (repo, cache) = fixture();
    let repo_s = repo.to_string_lossy().into_owned();
    let java = repo.parent().unwrap().join("javarepo");
    std::fs::create_dir_all(&java).unwrap();
    std::fs::write(java.join("A.java"), "class A {}").unwrap();
    let java_s = java.to_string_lossy().into_owned();
    let msgs = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        call(
            3,
            "explain",
            json!({ "repo": repo_s, "symbol": "helper", "format": "json" }),
        ),
        call(
            4,
            "span",
            json!({ "repo": repo_s, "symbol": "inc", "code": true }),
        ),
        call(
            5,
            "impact",
            json!({ "repo": repo_s, "symbol": "helper", "format": "json" }),
        ),
        call(6, "explain", json!({ "repo": repo_s, "symbol": "helpr" })),
        json!({ "jsonrpc": "2.0", "id": 7, "method": "no/such" }),
        call(8, "flow", json!({ "repo": repo_s, "to": "helper" })),
        call(
            9,
            "impact",
            json!({ "repo": repo_s, "symbol": "helper", "format": "json", "exclude_tests": true }),
        ),
        call(
            10,
            "walk",
            json!({ "repo": repo_s, "symbol": "twice", "format": "json" }),
        ),
        call(11, "languages", json!({ "repo": repo_s })),
        call(12, "languages", json!({ "repo": java_s })),
        call(13, "span", json!({ "repo": java_s, "symbol": "A" })),
    ];
    let replies = exchange(&cache, &msgs);
    // The notification gets no reply.
    assert_eq!(replies.len(), 13, "{replies:#?}");
    let by_id = |id: u64| replies.iter().find(|r| r["id"] == id).unwrap();
    let tool_json = |id: u64| tool_json(&replies, id);

    let init = &by_id(1)["result"];
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["serverInfo"]["name"], "lcw-mcp");
    assert!(init["capabilities"]["tools"].is_object());

    let tools: Vec<&str> = by_id(2)["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for want in [
        "explain",
        "callers",
        "callees",
        "impact",
        "span",
        "flow",
        "outline",
        "entries",
        "search_symbol",
        "crates",
        "api",
        "cfg",
        "advise",
        "walk",
        "languages",
    ] {
        assert!(tools.contains(&want), "missing tool {want}");
    }

    let (explain, err) = tool_json(3);
    assert!(!err);
    assert_eq!(explain["schema"], 1);
    assert!(explain["qualified_name"]
        .as_str()
        .unwrap()
        .ends_with("helper"));
    assert!(explain["callers"][0]["qualified_name"]
        .as_str()
        .unwrap()
        .ends_with("inc"));
    assert_eq!(explain["at"], "src/lib.rs:6", "relative to `repo`");

    let (span, _) = tool_json(4);
    assert_eq!(
        (span["start_line"].as_u64(), span["end_line"].as_u64()),
        (Some(1), Some(4))
    );
    assert_eq!(
        span["code"],
        "/// Adds one.\npub fn inc(x: i32) -> i32 {\n    helper(x) + 1\n}"
    );

    let (impact, _) = tool_json(5);
    assert_eq!(
        impact["total_callers"], 3,
        "the cfg(test) caller counts: {impact}"
    );
    assert_eq!(impact["by_depth"], json!([2, 1]));
    let (impact, _) = tool_json(9);
    assert_eq!(impact["total_callers"], 2, "{impact}");
    assert_eq!(impact["by_depth"], json!([1, 1]));

    let (missing, err) = tool_json(6);
    assert!(err);
    assert_eq!(missing["error"], "not_found");
    assert!(missing["candidates"][0]["qualified_name"]
        .as_str()
        .unwrap()
        .ends_with("helper"));

    assert_eq!(by_id(7)["error"]["code"], -32601);

    // No `main` and no `from`: the uncalled public `twice` is the entry.
    let (flow, err) = tool_json(8);
    assert!(!err, "{flow}");
    assert!(
        flow["source"].as_str().unwrap().ends_with("twice"),
        "{flow}"
    );
    assert_eq!(flow["entry_kind"], "root");
    assert_eq!(flow["hops"], 2);

    let (langs, err) = tool_json(11);
    assert!(!err, "{langs}");
    assert_eq!(langs["supported"][0]["id"], "rust");
    assert_eq!(langs["unsupported"].as_array().unwrap().len(), 0);

    let (langs, err) = tool_json(12);
    assert!(!err, "{langs}");
    assert_eq!(langs["supported"].as_array().unwrap().len(), 0);
    assert_eq!(langs["unsupported"][0]["ext"], "java");

    let (unsup, err) = tool_json(13);
    assert!(err, "{unsup}");
    assert_eq!(unsup["error"], "unsupported_language");
    assert_eq!(unsup["unsupported"][0]["ext"], "java");
    assert_eq!(unsup["supported"].as_array().unwrap().len(), 0);

    let (walk, err) = tool_json(10);
    assert!(!err, "{walk}");
    // twice -> inc -> helper; the 3-line leaf `helper` folds into `inc`.
    let steps = walk["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{walk}");
    assert!(steps[1]["qualified_name"]
        .as_str()
        .unwrap()
        .ends_with("inc"));
    assert_eq!(steps[1]["parent"], 0);
    assert!(steps[1]["site"]
        .as_str()
        .unwrap()
        .ends_with("src/lib.rs:11"));
    assert!(steps[1]["folded"][0].as_str().unwrap().ends_with("helper"));

    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[test]
fn cfg_honors_the_token_budget_and_marks_a_cut_diagram() {
    let (repo, cache) = fixture();
    let mut src = String::from("pub fn big(x: i32) -> i32 {\n    let mut t = 0;\n");
    for i in 0..120 {
        src.push_str(&format!("    if x > {i} {{\n        t += {i};\n    }}\n"));
    }
    src.push_str("    t\n}\n");
    std::fs::write(repo.join("src/big.rs"), src).unwrap();
    let repo_s = repo.to_string_lossy().into_owned();

    let mut child = Command::new(env!("CARGO_BIN_EXE_lcw-mcp"))
        .env("LIVEWALK_CACHE_HOME", &cache)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lcw-mcp");
    let call = |id: u64, args: Value| json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "cfg", "arguments": args } });
    {
        let stdin = child.stdin.as_mut().unwrap();
        let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } } });
        for m in [
            init,
            call(2, json!({ "repo": repo_s, "symbol": "big" })),
            call(3, json!({ "repo": repo_s, "symbol": "big", "budget": 0 })),
        ] {
            writeln!(stdin, "{m}").unwrap();
        }
    }
    drop(child.stdin.take());
    let replies: Vec<Value> = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    assert!(child.wait().unwrap().success());
    let text = |id: u64| -> String {
        let r = replies.iter().find(|r| r["id"] == id).unwrap();
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // Default budget (4000 tokens): cut, within budget, and marked.
    let cut: Value = serde_json::from_str(&text(2)).unwrap();
    assert!(text(2).len() <= 4000 * 4, "{} bytes", text(2).len());
    assert_eq!(cut["truncated"], true, "{cut}");
    assert!(cut["nodes_more"].as_u64().unwrap() > 0);

    // `budget: 0` is the whole diagram.
    let whole: Value = serde_json::from_str(&text(3)).unwrap();
    assert!(whole.get("nodes_more").is_none(), "{whole}");
    assert!(whole["nodes"].as_array().unwrap().len() > cut["nodes"].as_array().unwrap().len());
}

/// Paths are relative to `repo` by default (span and flow included), and
/// absolute with `absolute_paths: true`; reading code works with both.
#[test]
fn paths_are_repo_relative_unless_absolute_paths() {
    let (repo, cache) = fixture();
    let repo_s = repo.to_string_lossy().into_owned();
    let abs_file = repo.canonicalize().unwrap().join("src").join("lib.rs");
    let abs_file = lcw_core::display_path(&abs_file);
    let msgs = [
        call(1, "span", json!({ "repo": repo_s, "symbol": "helper" })),
        call(
            2,
            "flow",
            json!({ "repo": repo_s, "to": "helper", "snippets": true }),
        ),
        call(
            3,
            "span",
            json!({ "repo": repo_s, "symbol": "helper", "code": true, "absolute_paths": true }),
        ),
        call(
            4,
            "explain",
            json!({ "repo": repo_s, "symbol": "helper", "absolute_paths": true, "format": "json" }),
        ),
    ];
    let replies = exchange(&cache, &msgs);

    let (span, err) = tool_json(&replies, 1);
    assert!(!err, "{span}");
    assert_eq!(span["file"], "src/lib.rs", "{span}");

    let (flow, err) = tool_json(&replies, 2);
    assert!(!err, "{flow}");
    let text = flow.to_string();
    assert!(text.contains("src/lib.rs"), "{flow}");
    assert!(!text.contains(&abs_file), "no absolute path: {flow}");
    assert!(text.contains("helper(x) + 1"), "snippets read: {flow}");

    let (span, err) = tool_json(&replies, 3);
    assert!(!err, "{span}");
    assert_eq!(span["file"], abs_file.as_str(), "{span}");
    assert_eq!(span["code"], "fn helper(x: i32) -> i32 {\n    x\n}");

    let (explain, err) = tool_json(&replies, 4);
    assert!(!err, "{explain}");
    assert_eq!(explain["at"], format!("{abs_file}:6"));

    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// The five navigation tools answer in the CLI's compact text by default,
/// JSON on request; errors stay JSON.
#[test]
fn navigation_tools_answer_in_text_unless_format_json() {
    let (repo, cache) = fixture();
    let repo_s = repo.to_string_lossy().into_owned();
    let tools = ["explain", "callers", "callees", "impact", "walk"];
    let mut msgs = Vec::new();
    for (i, name) in (0u64..).zip(tools) {
        let symbol = if i == 2 || i == 4 { "twice" } else { "helper" };
        let base = json!({ "repo": repo_s, "symbol": symbol });
        let mut as_json = base.clone();
        as_json["format"] = json!("json");
        msgs.push(call(i * 2 + 1, name, base));
        msgs.push(call(i * 2 + 2, name, as_json));
    }
    msgs.push(call(
        20,
        "explain",
        json!({ "repo": repo_s, "symbol": "helper", "format": "yaml" }),
    ));
    let replies = exchange(&cache, &msgs);
    let text = |id: u64| -> &str {
        let r = replies.iter().find(|r| r["id"] == id).unwrap();
        r["result"]["content"][0]["text"].as_str().unwrap()
    };

    let heads = [
        "helper\n  kind:",
        "callers of ",
        "calls from ",
        "impact of ",
        "walk from ",
    ];
    for (i, (name, head)) in (0u64..).zip(tools.into_iter().zip(heads)) {
        let t = text(i * 2 + 1);
        assert!(t.contains(head), "{name}: {t}");
        assert!(serde_json::from_str::<Value>(t).is_err(), "{name}: {t}");
        let (v, err) = tool_json(&replies, i * 2 + 2);
        assert!(!err, "{name}: {v}");
        assert_eq!(v["schema"], 1, "{name}: {v}");
    }
    let (bad, err) = tool_json(&replies, 20);
    assert!(err && bad["error"] == "bad_argument", "{bad}");

    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Text results are cut by the same budget, ending in a `+N more` marker.
#[test]
fn text_results_honor_the_token_budget() {
    let (repo, cache) = fixture();
    let mut src = String::from("pub fn hub() {}\n");
    for i in 0..60 {
        src.push_str(&format!("pub fn caller{i}() {{\n    hub();\n}}\n"));
    }
    std::fs::write(repo.join("src/hub.rs"), src).unwrap();
    let repo_s = repo.to_string_lossy().into_owned();
    let args = |budget: u64| json!({ "repo": repo_s, "symbol": "hub", "budget": budget });
    let replies = exchange(
        &cache,
        &[call(1, "explain", args(200)), call(2, "explain", args(0))],
    );
    let text = |id: u64| -> &str {
        let r = replies.iter().find(|r| r["id"] == id).unwrap();
        r["result"]["content"][0]["text"].as_str().unwrap()
    };
    assert!(text(1).len() <= 200 * 4, "{}", text(1));
    assert!(text(1).contains(" more"), "{}", text(1));
    assert!(text(2).len() > text(1).len() && !text(2).contains("... +"));

    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[test]
fn advise_lists_each_kinds_why_and_fix_once() {
    let (repo, cache) = fixture();
    // Two loops doing one read per element: two findings of one kind.
    let mut src = String::new();
    for name in ["one", "two"] {
        src.push_str(&format!(
            "pub fn {name}(ids: Vec<u32>) {{\n    for id in ids {{\n        std::fs::read(id.to_string()).unwrap();\n    }}\n}}\n"
        ));
    }
    std::fs::write(repo.join("src/loops.rs"), src).unwrap();
    let repo_s = repo.to_string_lossy().into_owned();
    let replies = exchange(&cache, &[call(1, "advise", json!({ "repo": repo_s }))]);
    let (v, err) = tool_json(&replies, 1);
    assert!(!err, "{v}");
    let findings = v["findings"].as_array().unwrap();
    assert!(findings.len() >= 2, "{v}");
    for f in findings {
        assert!(f.get("why").is_none() && f.get("fix").is_none(), "{v}");
        let kind = f["kind"].as_str().unwrap();
        assert!(v["kinds"][kind]["why"].is_string(), "{v}");
        assert!(v["kinds"][kind]["fix"].is_string(), "{v}");
    }

    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}
