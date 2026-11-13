import { describe, expect, it } from 'vite-plus/test';
import { parseRoute, projectPath, sessionPath, boardPath, boardProjectPath } from './navigation';

describe('browser routes', () => {
  it('parses resource paths and tolerates a trailing slash', () => {
    expect(parseRoute('/')).toEqual({ kind: 'home' });
    expect(parseRoute('/projects/project-one/')).toEqual({ kind: 'project', projectId: 'project-one' });
    expect(parseRoute('/sessions/session-1')).toEqual({ kind: 'session', sessionId: 'session-1' });
    expect(parseRoute('/board')).toEqual({ kind: 'board' });
    expect(parseRoute('/board/projects/project-one')).toEqual({
      kind: 'board-project',
      projectId: 'project-one',
    });
    expect(parseRoute('/board/sessions/session-1')).toEqual({ kind: 'board', previewId: 'session-1' });
    expect(parseRoute('/bots')).toEqual({ kind: 'bots' });
    expect(parseRoute('/bots/one')).toEqual({ kind: 'unknown' });
  });

  it('rejects malformed paths and encodes resource identifiers', () => {
    expect(parseRoute('/sessions/one/two')).toEqual({ kind: 'unknown' });
    expect(parseRoute('/projects/project%2Fone')).toEqual({ kind: 'unknown' });
    expect(parseRoute('/sessions/%E0%A4%A')).toEqual({ kind: 'unknown' });
    expect(projectPath('project/one')).toBe('/projects/project%2Fone');
    expect(sessionPath('session one')).toBe('/sessions/session%20one');
    expect(boardProjectPath('project one')).toBe('/board/projects/project%20one');
    expect(parseRoute('/board/projects/project%2Fone')).toEqual({ kind: 'unknown' });
    expect(boardPath()).toBe('/board');
    expect(boardPath('session one')).toBe('/board/sessions/session%20one');
  });
});
