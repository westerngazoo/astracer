/**
 * Whether to lock the editor group a new graph panel opened in, so files the
 * user opens later (Explorer, Quick Open, Go to Definition) land beside the
 * graph instead of covering it. VS Code locks a Markdown preview's group the
 * same way (`workbench.editor.autoLockGroups`), but that setting only takes
 * built-in editor types, so the extension locks its own group.
 *
 * Only a group holding nothing but the panel is locked: a group that already
 * has the user's files must keep taking new ones.
 *
 * @param panelActive the panel is the active editor (its group is the one
 *   `workbench.action.lockEditorGroup` would lock)
 * @param tabsInGroup tabs in the panel's group, the panel included
 */
export function shouldLockGroup(panelActive: boolean, tabsInGroup: number): boolean {
  return panelActive && tabsInGroup === 1;
}
