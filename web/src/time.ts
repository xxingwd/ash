/** Server timestamps are fixed-width UTC ISO strings, so lexical order is chronological. */
export function compareTimestamps(a: string, b: string) {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Format an already parsed instant in the browser's local timezone. */
export function formatLocalTime(value: Date) {
  return value.toLocaleString();
}
