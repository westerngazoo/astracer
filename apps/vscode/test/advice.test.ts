import { strict as assert } from "assert";
import { test } from "node:test";

import {
  adviceMessage,
  adviceSummary,
  adviseArgs,
  AdviceFinding,
  parseAdvice,
  parseSite,
  planDiagnostics,
  severityFor,
} from "../src/advice";

// Trimmed from a real `lcw advise . --exclude-tests --json --limit 2` run on this repo.
const REAL = JSON.stringify({
  counts: { P1: 11, P2: 8 },
  excluded_tests: true,
  findings: [
    {
      dimension: "incrementality",
      evidence: { calls_in: 71, lines: 4244 },
      fix: "Split the stable core.",
      kind: "crate_blast_radius",
      priority: "P1",
      symbol: "lcw-query",
      title: "Changing `lcw-query` recompiles 6 crates",
      why: "A low-level crate that changes often forces every dependent to rebuild.",
    },
    {
      at: "crates/lcw-engine/src/cache.rs:310",
      dimension: "perf",
      evidence: { io_calls_in_loop: 3 },
      fix: "Fetch the whole batch before the loop.",
      kind: "n_plus_one",
      priority: "P1",
      sites: ["crates/lcw-engine/src/cache.rs:311", "crates/lcw-engine/src/cache.rs:346"],
      symbol: "lcw_engine::cache::clean_cache_dirs_in",
      title: "N+1: `cache::clean_cache_dirs_in` does I/O per loop iteration",
      why: "One round trip per element.",
    },
  ],
  findings_more: 17,
  schema: 1,
});

function finding(over: Partial<AdviceFinding> = {}): AdviceFinding {
  return { priority: "P0", dimension: "perf", kind: "k", title: "t", why: "w", fix: "f", ...over };
}

test("advise arguments carry the limit, language, test exclusion and root", () => {
  assert.deepEqual(adviseArgs("/r", { excludeTests: true, limit: 500, language: "rust" }), [
    "advise", "--json", "--limit", "500", "--language", "rust", "--exclude-tests", "--path", "/r",
  ]);
  assert.deepEqual(adviseArgs("/r", { excludeTests: false, limit: 10 }), [
    "advise", "--json", "--limit", "10", "--path", "/r",
  ]);
});

test("real advise output parses, crate-level findings included", () => {
  const r = parseAdvice(REAL);
  assert.equal(r.findings.length, 2);
  assert.equal(r.more, 17);
  assert.equal(r.skipped, 0);
  assert.equal(adviceSummary(r), "2 findings: 0 P0, 2 P1, 0 P2 (+17 not shown)");
});

test("output that is not schema-1 advise JSON is rejected", () => {
  assert.throws(() => parseAdvice("not json"));
  assert.throws(() => parseAdvice("[]"));
  assert.throws(() => parseAdvice(JSON.stringify({ findings: [] })), /schema-1/);
  assert.throws(() => parseAdvice(JSON.stringify({ schema: 2, findings: [] })), /schema-1/);
  assert.throws(() => parseAdvice(JSON.stringify({ schema: 1, findings: {} })), /schema-1/);
});

test("malformed findings are dropped and counted, the rest kept", () => {
  const r = parseAdvice(
    JSON.stringify({
      schema: 1,
      findings: [
        finding(),
        finding({ priority: "P9" as never }),
        { ...finding(), title: 3 },
        finding({ at: 42 as never }),
        finding({ sites: [1] as never }),
        null,
        "x",
      ],
    }),
  );
  assert.equal(r.findings.length, 1);
  assert.equal(r.skipped, 6);
  assert.equal(r.more, 0);
});

test("severity: advice never reports as an error", () => {
  assert.equal(severityFor("P0"), "warning");
  assert.equal(severityFor("P1"), "information");
  assert.equal(severityFor("P2"), "hint");
});

test("sites parse with or without a symbol, and reject bad lines", () => {
  assert.deepEqual(parseSite("src/a.rs:12"), { file: "src/a.rs", line: 12 });
  assert.deepEqual(parseSite("src/a.rs:12 cache::get"), { file: "src/a.rs", line: 12, label: "cache::get" });
  assert.deepEqual(parseSite("dir with space/a.rs:3"), { file: "dir with space/a.rs", line: 3 });
  assert.equal(parseSite("src/a.rs"), undefined);
  assert.equal(parseSite("src/a.rs:0"), undefined);
  assert.equal(parseSite("src/a.rs:-4"), undefined);
  assert.equal(parseSite(":12"), undefined);
  assert.equal(parseSite(""), undefined);
});

test("diagnostics are planned per file; findings without a location are left out", () => {
  const plan = planDiagnostics(parseAdvice(REAL).findings);
  assert.deepEqual([...plan.keys()], ["crates/lcw-engine/src/cache.rs"]);
  const [d] = plan.get("crates/lcw-engine/src/cache.rs") ?? [];
  assert.equal(d.line, 310);
  assert.equal(d.severity, "information");
  assert.equal(d.code, "n_plus_one");
  assert.deepEqual(d.related.map((s) => s.line), [311, 346]);
  assert.match(d.message, /^P1 N\+1: .*\nWhy: One round trip per element\.\nFix: Fetch the whole batch/);
});

test("several findings in one file stay together; unparsable at is skipped", () => {
  const plan = planDiagnostics([
    finding({ at: "a.rs:1" }),
    finding({ at: "a.rs:9", priority: "P2", sites: ["bad", "b.rs:2 f"] }),
    finding({ at: "a.rs" }),
  ]);
  assert.equal(plan.size, 1);
  const list = plan.get("a.rs") ?? [];
  assert.deepEqual(list.map((d) => [d.line, d.severity]), [[1, "warning"], [9, "hint"]]);
  assert.deepEqual(list[1].related, [{ file: "b.rs", line: 2, label: "f" }]);
  assert.equal(adviceMessage(finding()), "P0 t\nWhy: w\nFix: f");
});
