export function visibleSessionIds(
  ids: readonly string[],
  limit: number,
  selected: string | null,
  scope?: HTMLElement,
) {
  const rows = ids.slice(0, limit);
  const active = typeof document === 'undefined' ? null : document.activeElement;
  const focused =
    !scope || (active && scope.contains(active))
      ? active?.closest<HTMLElement>('[data-session]')?.dataset.session
      : undefined;
  for (const id of [selected, focused]) if (id && ids.includes(id) && !rows.includes(id)) rows.push(id);
  return rows;
}

export function projectName(project: { directory: string; name?: string | null }) {
  return project.name || project.directory.split(/[\\/]/).filter(Boolean).at(-1) || project.directory;
}

export function sessionLabel(row: { title: string | null; name: string }) {
  return row.title || (row.name === 'root' ? '新会话' : row.name);
}
