export function readPreference(key: string) {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function readLastSession() {
  try {
    const value: unknown = JSON.parse(readPreference('ash.last-session') ?? 'null');
    return value !== null && typeof value === 'object' && 'id' in value && typeof value.id === 'string'
      ? value.id
      : null;
  } catch {
    return null;
  }
}

export function writePreference(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    /* Optional local preferences. */
  }
}
