import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  completeSession,
  projectViews,
  sessionViews,
  visitProject,
  visitSession,
  messageInput,
  composerFromInput,
  saveInput,
} from './session-view';

const project = { id: 'p', directory: '/project', name: null, archived: false };
afterEach(() => {
  vi.unstubAllGlobals();
  projectViews.clear();
  sessionViews.clear();
});
describe('visited session views', () => {
  it('keeps one new-session input per project and persists it without a session id', () => {
    const saved = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => saved.get(key) ?? null,
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    const input = visitProject(project);
    input.setComposer('message', 'Unsent input');
    saveInput(input);
    expect(input.sessionId).toBeNull();
    expect(input.target()).toEqual({ kind: 'project' });
    expect(input.workspace.find('info')?.spec).toMatchObject({ sessionId: null });
    expect(visitProject(project)).toBe(input);
    expect(visitProject({ ...project, id: 'other-project' }).composer.message).toBe('');
    expect([...saved.keys()]).toEqual(['ash.input.p/']);
    projectViews.clear();
    expect(visitProject(project).composer.message).toBe('Unsent input');
  });
  it('restores persisted input and request recovery on first visit without overwriting cached edits', () => {
    const input = { content: [{ kind: 'text', text: 'Unconfirmed input' }] };
    const pending = { id: 'message', session: 'a', branch: 'a-branch', text: 'Unconfirmed input', input };
    const copy = { source_session_id: 'a', session_id: 'copy' };
    const saved = new Map([
      ['ash.uncertain.a', JSON.stringify(pending)],
      ['ash.copy.a', JSON.stringify(copy)],
    ]);
    vi.stubGlobal('localStorage', { getItem: (key: string) => saved.get(key) ?? null });
    const view = visitSession('a', project);
    expect(view.composer.message).toBe('Unconfirmed input');
    expect(view.uncertain).toEqual(pending);
    expect(view.pendingCopy).toEqual(copy);
    view.setComposer('message', 'Changed locally');
    expect(visitSession('a', project).composer.message).toBe('Changed locally');
  });
  it('keeps images and named text files in the submitted input', () => {
    expect(
      composerFromInput(
        messageInput('看一下', [
          { kind: 'file', name: 'note.rs', text: 'fn main() {}' },
          { kind: 'image', media_type: 'image/png', data: 'aW1hZ2U=' },
        ]),
      ),
    ).toEqual({
      message: '看一下',
      attachments: [
        { kind: 'file', name: 'note.rs', text: 'fn main() {}' },
        { kind: 'image', media_type: 'image/png', data: 'aW1hZ2U=' },
      ],
    });
  });
  it('migrates a legacy session draft to the current key once', () => {
    const storage = new Map<string, string>([
      ['ash.draft.a', JSON.stringify({ text: 'Legacy A', attachments: [] })],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    });
    const view = visitSession('a', project);
    expect(view.composer.message).toBe('Legacy A');
    expect(storage.get('ash.input.p/a')).toContain('Legacy A');
    expect(storage.has('ash.draft.a')).toBe(false);
    view.setComposer({ message: '', attachments: [] });
    saveInput(view);
    sessionViews.clear();
    expect(visitSession('a', project).composer.message).toBe('');
  });
  it('prefers current input and removes stale legacy copies', () => {
    const storage = new Map<string, string>([
      ['ash.input.p/a', JSON.stringify({ text: 'Current', attachments: [] })],
      ['ash.draft.a', JSON.stringify({ text: 'Obsolete', attachments: [] })],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    });
    expect(visitSession('a', project).composer.message).toBe('Current');
    expect(storage.has('ash.draft.a')).toBe(false);
  });
  it('keeps a legacy draft if migration cannot save its replacement', () => {
    const saved = JSON.stringify({ text: 'Keep me', attachments: [] });
    const removeItem = vi.fn();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => (key === 'ash.draft.a' ? saved : null),
      setItem: () => {
        throw new Error('Storage full');
      },
      removeItem,
    });
    expect(visitSession('a', project).composer.message).toBe('Keep me');
    expect(removeItem).not.toHaveBeenCalled();
  });
  it('restores uncertain submissions even without a regular draft', () => {
    const uncertain = { id: 'm', session: 'a', branch: 'b', text: 'Retry', input: messageInput('Retry', []) };
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => (key === 'ash.uncertain.a' ? JSON.stringify(uncertain) : null),
    });
    const view = visitSession('a', project);
    expect(view.uncertain).toEqual(uncertain);
    expect(view.composer.message).toBe('Retry');
  });
  it('does not use a pending creation draft for another session', () => {
    const storage = new Map<string, string>([
      ['ash.create.p', JSON.stringify({ session_id: 'creating', project_id: 'p', model: 'fixture/coding' })],
      ['ash.draft.creating', JSON.stringify({ text: 'Wrong session', attachments: [] })],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    });
    expect(visitSession('existing', project).composer.message).toBe('');
    expect(visitProject(project).composer.message).toBe('Wrong session');
    expect(storage.has('ash.draft.creating')).toBe(false);
  });
  it('creates local state only on visit and restores the same workspace and input', () => {
    expect(sessionViews.size).toBe(0);
    const a = visitSession('a', project);
    a.setComposer({ message: 'Unsent A', attachments: [] });
    a.workspace.open({ kind: 'web', url: 'https://example.invalid' });
    const b = visitSession('b', project);
    expect(b.composer.message).toBe('');
    expect(b.workspace.panels()).toHaveLength(3);
    expect(visitSession('a', project)).toBe(a);
    expect(visitSession('a', project).composer.message).toBe('Unsent A');
    expect(sessionViews.size).toBe(2);
  });
  it('moves the project draft to the same view when the host creates the session', () => {
    const storage = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    });
    const draft = visitProject(project);
    const workspace = draft.workspace;
    draft.setComposer({ message: 'Create once', attachments: [] });
    completeSession(draft, 'destination');
    expect(visitSession('destination', project)).toBe(draft);
    expect(draft.sessionId).toBe('destination');
    expect(draft.workspace).toBe(workspace);
    expect(draft.composer.message).toBe('Create once');
  });
});
