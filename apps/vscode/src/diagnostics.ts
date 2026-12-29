import * as path from "path";
import * as vscode from "vscode";

import {
  AdviceReport,
  adviceSummary,
  adviseArgs,
  parseAdvice,
  planDiagnostics,
  Severity,
} from "./advice";
import { Lcw, LcwError } from "./lcw";
import { openLocation, resolveFile } from "./nav";
import { chooseLanguage } from "./openHere";
import { projectRootFor } from "./projectRoot";
import { CANCELLED } from "./protocol";

/** Enough for every finding of a large workspace; `lcw` reports the rest as `findings_more`. */
const ADVISE_LIMIT = 500;

const SEVERITY: Record<Severity, vscode.DiagnosticSeverity> = {
  warning: vscode.DiagnosticSeverity.Warning,
  information: vscode.DiagnosticSeverity.Information,
  hint: vscode.DiagnosticSeverity.Hint,
};

interface RootAdvice {
  root: string;
  language?: string;
  report: AdviceReport;
  /** Absolute paths this root put diagnostics on, so a re-run clears them. */
  files: vscode.Uri[];
}

/**
 * `lcw advise` findings in the Problems view, one run per project root.
 * The extension only places what `lcw` reports; ranking and detection live
 * in `lcw_agent::advise` (AGENTS.md: front ends render).
 */
export class AdviceDiagnostics implements vscode.Disposable {
  private readonly collection = vscode.languages.createDiagnosticCollection("livewalk");
  private readonly roots = new Map<string, RootAdvice>();
  private readonly running = new Set<string>();

  constructor(private readonly lcw: Lcw) {}

  /** Run advise for the project of the active editor (else the first workspace folder). */
  async runForActive(): Promise<void> {
    const target = activeTarget();
    if (!target) {
      void vscode.window.showWarningMessage("Livewalk: open a folder or a source file first");
      return;
    }
    const root = projectRootFor(target);
    const language = await chooseLanguage(this.lcw, root, target);
    if (language === null) {
      return;
    }
    await this.run(root, language);
  }

  /** Re-run every root that already has advice and contains `file` (on save). */
  async refreshFor(file: string): Promise<void> {
    for (const a of this.roots.values()) {
      if (isInside(file, a.root) && !this.running.has(a.root)) {
        await this.run(a.root, a.language, true);
      }
    }
  }

  /** Quick pick of every finding of the active root, crate-level ones included; picking jumps. */
  async show(): Promise<void> {
    const target = activeTarget();
    const advice =
      (target && this.roots.get(projectRootFor(target))) ?? [...this.roots.values()][0];
    if (!advice) {
      await this.runForActive();
      return this.roots.size > 0 ? this.show() : undefined;
    }
    const items = advice.report.findings.map((f) => ({
      label: `${f.priority} ${f.title}`,
      description: f.at ?? f.symbol ?? "",
      detail: `${f.dimension} · ${f.fix}`,
      finding: f,
    }));
    const picked = await vscode.window.showQuickPick(items, {
      title: `Livewalk advice: ${adviceSummary(advice.report)}`,
      placeHolder: advice.root,
      matchOnDescription: true,
      matchOnDetail: true,
    });
    if (picked?.finding.at) {
      await openLocation(advice.root, picked.finding.at);
    }
  }

  clear(): void {
    this.collection.clear();
    this.roots.clear();
  }

  dispose(): void {
    this.collection.dispose();
  }

  private async run(root: string, language: string | undefined, quiet = false): Promise<void> {
    const excludeTests = vscode.workspace
      .getConfiguration("livewalk")
      .get<boolean>("advise.excludeTests", true);
    this.running.add(root);
    try {
      const stdout = await vscode.window.withProgress(
        {
          location: quiet ? vscode.ProgressLocation.Window : vscode.ProgressLocation.Notification,
          title: `Livewalk: advising ${root}`,
          cancellable: !quiet,
        },
        (_p, cancel) =>
          this.lcw.run(adviseArgs(root, { language, excludeTests, limit: ADVISE_LIMIT }), {
            cwd: root,
            cancel,
          }),
      );
      const report = parseAdvice(stdout);
      this.place(root, language, report);
      if (!quiet) {
        void vscode.window
          .showInformationMessage(`Livewalk: ${adviceSummary(report)}`, "Show Advice")
          .then((choice) => (choice ? this.show() : undefined));
      }
    } catch (e) {
      // A cancel is the user's choice; a failed on-save refresh keeps the old advice quietly.
      if (quiet || (e instanceof LcwError && e.message === CANCELLED)) {
        return;
      }
      throw e;
    } finally {
      this.running.delete(root);
    }
  }

  private place(root: string, language: string | undefined, report: AdviceReport): void {
    for (const uri of this.roots.get(root)?.files ?? []) {
      this.collection.delete(uri);
    }
    const files: vscode.Uri[] = [];
    for (const [file, planned] of planDiagnostics(report.findings)) {
      const uri = vscode.Uri.file(resolveFile(root, file));
      const diagnostics = planned.map((p) => {
        const d = new vscode.Diagnostic(lineRange(p.line), p.message, SEVERITY[p.severity]);
        d.source = "livewalk";
        d.code = p.code;
        d.relatedInformation = p.related.map(
          (s) =>
            new vscode.DiagnosticRelatedInformation(
              new vscode.Location(vscode.Uri.file(resolveFile(root, s.file)), lineRange(s.line)),
              s.label ?? "also here",
            ),
        );
        return d;
      });
      this.collection.set(uri, diagnostics);
      files.push(uri);
    }
    this.roots.set(root, { root, language, report, files });
  }
}

/** A whole 1-based line; VS Code clamps the end to the line's length. */
function lineRange(line: number): vscode.Range {
  return new vscode.Range(line - 1, 0, line - 1, Number.MAX_SAFE_INTEGER);
}

function activeTarget(): string | undefined {
  const doc = vscode.window.activeTextEditor?.document;
  if (doc?.uri.scheme === "file") {
    return doc.uri.fsPath;
  }
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

function isInside(file: string, root: string): boolean {
  const rel = path.relative(root, file);
  return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}
