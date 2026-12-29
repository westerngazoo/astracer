import * as fs from "fs";
import * as vscode from "vscode";

import { findProjectRoot, RootFs } from "./roots";

/**
 * The real-filesystem side of `roots.ts`: which project `lcw` analyzes for a
 * file or folder. Shared by the graph panel, navigation queries and advice so
 * all three agree on the root.
 */
const nodeFs: RootFs = {
  exists: (p) => fs.existsSync(p),
  read: (p) => {
    try {
      return fs.readFileSync(p, "utf8");
    } catch {
      return undefined;
    }
  },
};

export function isDirectory(p: string): boolean {
  try {
    return fs.statSync(p).isDirectory();
  } catch {
    return false;
  }
}

/** The project root `lcw` should analyze for a file or folder. */
export function projectRootFor(target: string, isDir = isDirectory(target)): string {
  const workspace = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(target))?.uri.fsPath;
  return findProjectRoot({ target, isDir, workspace }, nodeFs);
}
