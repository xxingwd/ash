/** Match every whitespace-separated term, regardless of order. */
export function filterCommands<T extends { label: string; detail: string; keywords?: string }>(
  commands: T[],
  query: string,
): T[] {
  if (!query.trim()) return commands;
  const terms = query.trim().toLocaleLowerCase().split(/\s+/);
  return commands.filter((command) => {
    const text = `${command.label} ${command.detail} ${command.keywords ?? ''}`.toLocaleLowerCase();
    return terms.every((term) => text.includes(term));
  });
}
