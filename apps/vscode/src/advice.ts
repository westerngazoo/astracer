/**
 * `lcw advise --json` (schema 1) as editor diagnostics. Pure (no `vscode`
 * import) so it is unit-tested in plain Node; `diagnostics.ts` turns the plan
 * into a `DiagnosticCollection`.
 */

export type Priority = "P0" | "P1" | "P2";

/** One ranked finding, as `lcw_agent::advise::advise_json` writes it. */
export interface AdviceFinding {
  priority: Priority;
  dimension: string;
  /** Stable machine name (`n_plus_one`, `god_type`, ...). */
  kind: string;
  title: string;
  /** `file:line`, relative to the analyzed root; absent for crate-level findings. */
  at?: string;
  symbol?: string;
  evidence?: Record<string, number>;
  /** Further `file:line` or `file:line symbol` locations. */
  sites?: string[];
  why: string;
  fix: string;
}

export interface AdviceReport {
  findings: AdviceFinding[];
  /** Findings `lcw` cut by `--limit` (`findings_more`). */
  more: number;
  /** Entries that did not have the schema-1 shape and were dropped. */
  skipped: number;
}

/** A source location with an optional label (a site's symbol). */
export interface AdviceLocation {
  file: string;
  line: number;
  label?: string;
}

export type Severity = "warning" | "information" | "hint";

/** A diagnostic to place; `file` is as `lcw` printed it (relative to the root). */
export interface PlannedDiagnostic {
  line: number;
  severity: Severity;
  message: string;
  code: string;
  related: AdviceLocation[];
}

export interface AdviseOptions {
  language?: string;
  excludeTests: boolean;
  limit: number;
}

/** `lcw advise` arguments for `root`. */
export function adviseArgs(root: string, opts: AdviseOptions): string[] {
  const args = ["advise", "--json", "--limit", String(opts.limit)];
  if (opts.language) {
    args.push("--language", opts.language);
  }
  if (opts.excludeTests) {
    args.push("--exclude-tests");
  }
  args.push("--path", root);
  return args;
}

/**
 * Parse `lcw advise --json` output. Throws on text that is not a schema-1
 * advise object; individual findings without the required fields are
 * dropped and counted in `skipped`, so one odd entry does not hide the rest.
 */
export function parseAdvice(stdout: string): AdviceReport {
  const v: unknown = JSON.parse(stdout);
  if (!isObject(v) || v.schema !== 1 || !Array.isArray(v.findings)) {
    throw new Error("lcw advise: unexpected output (expected schema-1 JSON with `findings`)");
  }
  const findings: AdviceFinding[] = [];
  for (const f of v.findings) {
    if (isFinding(f)) {
      findings.push(f);
    }
  }
  const more = typeof v.findings_more === "number" ? v.findings_more : 0;
  return { findings, more, skipped: v.findings.length - findings.length };
}

/**
 * Advice is a suggestion, never a build failure: P0 (fix first) is a
 * warning, P1 information, P2 a hint.
 */
export function severityFor(p: Priority): Severity {
  return p === "P0" ? "warning" : p === "P1" ? "information" : "hint";
}

/** `file:line` or `file:line symbol` (a site); `undefined` when there is no positive line. */
export function parseSite(site: string): AdviceLocation | undefined {
  const m = /^(.+?):(\d+)(?:\s+(\S.*))?$/.exec(site.trim());
  if (!m) {
    return undefined;
  }
  const line = Number(m[2]);
  if (line <= 0) {
    return undefined;
  }
  return m[3] ? { file: m[1], line, label: m[3] } : { file: m[1], line };
}

/** The diagnostic text: title, then why and fix on their own lines. */
export function adviceMessage(f: AdviceFinding): string {
  return `${f.priority} ${f.title}\nWhy: ${f.why}\nFix: ${f.fix}`;
}

/**
 * Diagnostics grouped by file (as `lcw` printed it). Findings without a
 * usable `at` (crate-level ones) are left out; `Show Advice` lists them.
 */
export function planDiagnostics(findings: AdviceFinding[]): Map<string, PlannedDiagnostic[]> {
  const byFile = new Map<string, PlannedDiagnostic[]>();
  for (const f of findings) {
    const at = f.at ? parseSite(f.at) : undefined;
    if (!at) {
      continue;
    }
    const related = (f.sites ?? []).map(parseSite).filter((s): s is AdviceLocation => s !== undefined);
    const list = byFile.get(at.file) ?? [];
    list.push({
      line: at.line,
      severity: severityFor(f.priority),
      message: adviceMessage(f),
      code: f.kind,
      related,
    });
    byFile.set(at.file, list);
  }
  return byFile;
}

/** One status line: `19 findings: 0 P0, 11 P1, 8 P2 (+15 not shown)`. */
export function adviceSummary(r: AdviceReport): string {
  const n = (p: Priority) => r.findings.filter((f) => f.priority === p).length;
  const more = r.more > 0 ? ` (+${r.more} not shown)` : "";
  return `${r.findings.length} findings: ${n("P0")} P0, ${n("P1")} P1, ${n("P2")} P2${more}`;
}

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function isFinding(v: unknown): v is AdviceFinding {
  if (!isObject(v)) {
    return false;
  }
  const str = (k: string) => typeof v[k] === "string";
  return (
    (v.priority === "P0" || v.priority === "P1" || v.priority === "P2") &&
    str("dimension") &&
    str("kind") &&
    str("title") &&
    str("why") &&
    str("fix") &&
    (v.at === undefined || str("at")) &&
    (v.sites === undefined || (Array.isArray(v.sites) && v.sites.every((s) => typeof s === "string")))
  );
}
