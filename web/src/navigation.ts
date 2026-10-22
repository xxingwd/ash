type Route =
  | { kind: 'home' }
  | { kind: 'project'; projectId: string }
  | { kind: 'session'; sessionId: string }
  | { kind: 'unknown' };

function decodeSegment(value: string) {
  try {
    const decoded = decodeURIComponent(value);
    return decoded && !decoded.includes('/') ? decoded : null;
  } catch {
    return null;
  }
}

export function parseRoute(pathname: string): Route {
  const segments = pathname.split('/').filter(Boolean);
  if (!segments.length) return { kind: 'home' };
  if (segments.length === 2 && segments[0] === 'projects') {
    const projectId = decodeSegment(segments[1]);
    if (projectId) return { kind: 'project', projectId };
  }
  if (segments.length === 2 && segments[0] === 'sessions') {
    const sessionId = decodeSegment(segments[1]);
    if (sessionId) return { kind: 'session', sessionId };
  }
  return { kind: 'unknown' };
}

export function projectPath(projectId: string) {
  return `/projects/${encodeURIComponent(projectId)}`;
}

export function sessionPath(sessionId: string) {
  return `/sessions/${encodeURIComponent(sessionId)}`;
}
