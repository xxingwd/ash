/** Build once per command list, then match every term in any order. */
export function commandSearch<T extends { label: string; detail: string; keywords?: string }>(
  commands: readonly T[],
) {
  const texts = commands.map(({ label, detail, keywords }) =>
    `${label} ${detail} ${keywords ?? ''}`.toLocaleLowerCase(),
  );
  return (query: string) => {
    if (!query.trim()) return commands;
    const terms = query.trim().toLocaleLowerCase().split(/\s+/);
    return commands.filter((_, index) => terms.every((term) => texts[index].includes(term)));
  };
}
