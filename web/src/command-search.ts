/** Match every whitespace-separated term, regardless of order. */
export function filterCommands<T extends { label: string; detail: string; keywords?: string }>(
  commands: T[],
  query: string,
): T[] {
  const terms = query.trim().toLocaleLowerCase().split(/\s+/);
  return commands.filter((command) =>
    terms.every((term) =>
      `${command.label} ${command.detail} ${command.keywords ?? ''}`.toLocaleLowerCase().includes(term),
    ),
  );
}
