type Route =
  | { kind: 'home' }
  | { kind: 'project'; projectId: string }
  | { kind: 'session'; sessionId: string }
  | { kind: 'board'; previewId?: string }
  | { kind: 'board-project'; projectId: string }
  | { kind: 'bots' }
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
  if (segments.length === 1 && segments[0] === 'bots') return { kind: 'bots' };
  if (segments.length === 2 && segments[0] === 'projects') {
    const projectId = decodeSegment(segments[1]);
    if (projectId) return { kind: 'project', projectId };
  }
  if (segments[0] === 'board') {
    if (segments.length === 1) return { kind: 'board' };
    if (segments.length === 3 && segments[1] === 'sessions') {
      const previewId = decodeSegment(segments[2]);
      if (previewId) return { kind: 'board', previewId };
    }
    if (segments.length === 3 && segments[1] === 'projects') {
      const projectId = decodeSegment(segments[2]);
      if (projectId) return { kind: 'board-project', projectId };
    }
    return { kind: 'unknown' };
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

export function boardPath(previewId?: string) {
  return previewId ? `/board/sessions/${encodeURIComponent(previewId)}` : '/board';
}

export function boardProjectPath(projectId: string) {
  return `/board/projects/${encodeURIComponent(projectId)}`;
}

export function botsPath() {
  return '/bots';
}
