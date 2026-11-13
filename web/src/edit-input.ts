export type Edit = { oldText: string; newText: string };
/** Only well-formed edit fragments can enter the diff viewer. */
export function editsOf(value: import('./protocol').Json | undefined): Edit[] {
  if (!Array.isArray(value)) return [];
  return value.filter(
    (edit): edit is Edit =>
      !!edit &&
      typeof edit === 'object' &&
      !Array.isArray(edit) &&
      typeof edit.oldText === 'string' &&
      typeof edit.newText === 'string',
  );
}
