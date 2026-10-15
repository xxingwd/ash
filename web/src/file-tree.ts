import type { DirectoryEntry } from './workspace-api';

export type TreeRow = DirectoryEntry & { depth: number; expanded: boolean };

export function flattenTree(
  root: string,
  children: (path: string) => readonly DirectoryEntry[],
  expanded: ReadonlySet<string>,
): TreeRow[] {
  const rows: TreeRow[] = [];
  const stack = children(root)
    .toReversed()
    .map((entry) => ({ ...entry, depth: 0 }));
  while (stack.length) {
    const entry = stack.pop()!;
    const open = entry.directory && expanded.has(entry.path);
    rows.push({ ...entry, expanded: open });
    if (open)
      stack.push(
        ...children(entry.path)
          .toReversed()
          .map((child) => ({ ...child, depth: entry.depth + 1 })),
      );
  }
  return rows;
}

export function changedTree(paths: readonly string[]) {
  const nodes = new Map<string, DirectoryEntry>();
  for (const file of paths) {
    const parts = file.split('/');
    parts.forEach((name, index) => {
      const path = parts.slice(0, index + 1).join('/');
      if (!nodes.has(path))
        nodes.set(path, {
          path,
          name,
          directory: index < parts.length - 1,
          symlink: false,
        });
    });
  }
  const children = new Map<string, DirectoryEntry[]>();
  for (const entry of nodes.values()) {
    const parent = entry.path.slice(0, Math.max(0, entry.path.lastIndexOf('/')));
    const entries = children.get(parent) ?? [];
    entries.push(entry);
    children.set(parent, entries);
  }
  for (const entries of children.values())
    entries.sort((a, b) => Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name));
  return {
    children,
    directories: [...nodes.values()].filter((entry) => entry.directory).map((entry) => entry.path),
  };
}
