import 'fake-indexeddb/auto';
import { openDB, deleteDB } from 'idb';
import { closeRecovery } from './recovery';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import {
  completeSession,
  forgetSessionInput,
  projectViews,
  sessionViews,
  visitProject,
  visitSession,
  messageInput,
  composerFromInput,
  saveInput,
} from './session-view';

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, removeItem: vi.fn() });
});
const project = { id: 'p', directory: '/project', name: null, archived: false };
afterEach(async () => {
  await closeRecovery();
  await deleteDB('ash-recovery');
  vi.unstubAllGlobals();
  projectViews.clear();
  sessionViews.clear();
});
describe('visited session views', () => {
  it('keeps one new-session input per project and persists it without a session id', async () => {
    const saved = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => saved.get(key) ?? null,
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    const input = await visitProject(project);
    input.setComposer('message', 'Unsent input');
    await saveInput(input);
    expect(input.sessionId).toBeNull();
    expect(input.target()).toEqual({ kind: 'project' });
    expect(input.workspace.find('info')?.spec).toMatchObject({ sessionId: null });
    expect(await visitProject(project)).toBe(input);
    expect((await visitProject({ ...project, id: 'other-project' })).composer.message).toBe('');
    expect([...saved.keys()]).toEqual([]);
    const database = await openDB('ash-recovery', 1);
    expect((await database.get('recovery', 'ash.input.p/')).value).toEqual({
      text: 'Unsent input',
      attachments: [],
    });
    database.close();
    projectViews.clear();
    expect((await visitProject(project)).composer.message).toBe('Unsent input');
  });
  it('persists a model-only project draft without creating a session or borrowing the default', async () => {
    const draft = await visitProject(project);
    draft.draftModel = 'fixture/local';
    await saveInput(draft);
    const database = await openDB('ash-recovery', 1);
    try {
      expect((await database.get('recovery', 'ash.input.p/')).value).toEqual({
        text: '',
        attachments: [],
        model: 'fixture/local',
      });
    } finally {
      database.close();
    }
    projectViews.clear();
    const restored = await visitProject(project);
    expect(restored.draftModel).toBe('fixture/local');
    expect(restored.composer.message).toBe('');
    expect(restored.target()).toEqual({ kind: 'project' });
    expect((await visitProject({ ...project, id: 'other-model-project' })).draftModel).toBeNull();
  });
  it('restores persisted input and request recovery on first visit without overwriting cached edits', async () => {
    const input = { content: [{ kind: 'text', text: 'Unconfirmed input' }] };
    const pending = { id: 'message', session: 'a', branch: 'a-branch', text: 'Unconfirmed input', input };
    const copy = { source_session_id: 'a', session_id: 'copy' };
    const saved = new Map([
      ['ash.uncertain.a', JSON.stringify(pending)],
      ['ash.copy.a', JSON.stringify(copy)],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => saved.get(key) ?? null,
      removeItem: (key: string) => saved.delete(key),
    });
    const view = await visitSession('a', project);
    expect(view.composer.message).toBe('Unconfirmed input');
    expect(view.uncertain).toEqual({ ...pending, mode: 'steer' });
    expect(view.pendingCopy).toEqual(copy);
    view.setComposer('message', 'Changed locally');
    expect((await visitSession('a', project)).composer.message).toBe('Changed locally');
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
  it('restores only current input keys and leaves obsolete drafts untouched', async () => {
    const storage = new Map([
      ['ash.input.p/a', JSON.stringify({ text: 'Current', attachments: [] })],
      ['ash.draft.a', JSON.stringify({ text: 'Obsolete', attachments: [] })],
      ['ash.draft.b', JSON.stringify({ text: 'Old session', attachments: [] })],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      removeItem: (key: string) => storage.delete(key),
    });
    expect((await visitSession('a', project)).composer.message).toBe('Current');
    expect((await visitSession('b', project)).composer.message).toBe('');
    expect(storage.has('ash.draft.a')).toBe(true);
  });
  it('restores uncertain submissions even without a regular draft', async () => {
    const uncertain = { id: 'm', session: 'a', branch: 'b', text: 'Retry', input: messageInput('Retry', []) };
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => (key === 'ash.uncertain.a' ? JSON.stringify(uncertain) : null),
      removeItem: vi.fn(),
    });
    const view = await visitSession('a', project);
    expect(view.uncertain).toEqual({ ...uncertain, mode: 'steer' });
    expect(view.composer.message).toBe('Retry');
  });
  it.each(['followup', 'steer', 'inject'])(
    'preserves the original %s mode when restoring a submission',
    async (mode) => {
      const uncertain = {
        id: 'm',
        session: 'a',
        branch: 'b',
        text: 'Retry',
        input: messageInput('Retry', []),
        mode,
      };
      vi.stubGlobal('localStorage', {
        getItem: (key: string) => (key === 'ash.uncertain.a' ? JSON.stringify(uncertain) : null),
        removeItem: vi.fn(),
      });
      expect((await visitSession('a', project)).uncertain).toEqual(uncertain);
    },
  );
  it('does not use a pending creation draft for another session', async () => {
    const storage = new Map<string, string>([
      ['ash.create.p', JSON.stringify({ session_id: 'creating', project_id: 'p', model: 'fixture/coding' })],
      ['ash.input.p/', JSON.stringify({ text: 'Creating session', attachments: [] })],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    });
    expect((await visitSession('existing', project)).composer.message).toBe('');
    expect((await visitProject(project)).composer.message).toBe('Creating session');
  });
  it('creates local state only on visit and restores the same workspace and input', async () => {
    expect(sessionViews.size).toBe(0);
    const a = await visitSession('a', project);
    a.setComposer({ message: 'Unsent A', attachments: [] });
    a.workspace.open({ kind: 'web', url: 'https://example.invalid' });
    const b = await visitSession('b', project);
    expect(b.composer.message).toBe('');
    expect(b.workspace.panels()).toHaveLength(4);
    expect(await visitSession('a', project)).toBe(a);
    expect((await visitSession('a', project)).composer.message).toBe('Unsent A');
    expect(sessionViews.size).toBe(2);
  });
  it('clears the saved project draft across duplicate deletion notifications for an unvisited creation', async () => {
    const storage = new Map([
      [
        'ash.create.p',
        JSON.stringify({ session_id: 'deleted-creation', project_id: 'p', model: 'fixture/coding' }),
      ],
      ['ash.input.p/', JSON.stringify({ text: 'Pending creation', attachments: [] })],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      removeItem: (key: string) => storage.delete(key),
    });
    await Promise.all([
      forgetSessionInput('deleted-creation', project.id),
      forgetSessionInput('deleted-creation'),
    ]);
    const database = await openDB('ash-recovery', 1);
    try {
      expect(await database.get('recovery', 'ash.create.p')).toMatchObject({ value: null });
      expect(await database.get('recovery', 'ash.input.p/')).toMatchObject({ value: null });
    } finally {
      database.close();
    }
  });
  it('shares the same prepared view and workspace across concurrent visits', async () => {
    const [firstProject, secondProject] = await Promise.all([visitProject(project), visitProject(project)]);
    expect(firstProject).toBe(secondProject);
    expect(firstProject.workspace).toBe(secondProject.workspace);
    const [firstSession, secondSession] = await Promise.all([
      visitSession('concurrent', project),
      visitSession('concurrent', project),
    ]);
    expect(firstSession).toBe(secondSession);
    expect(firstSession.workspace).toBe(secondSession.workspace);
    expect(projectViews.size).toBe(1);
    expect(sessionViews.size).toBe(1);
  });
  it('moves the project draft to the same view when the host creates the session', async () => {
    const storage = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    });
    const draft = await visitProject(project);
    const workspace = draft.workspace;
    draft.setComposer({ message: 'Create once', attachments: [] });
    await completeSession(draft, 'destination');
    expect(await visitSession('destination', project)).toBe(draft);
    expect(draft.sessionId).toBe('destination');
    expect(draft.workspace).toBe(workspace);
    expect(draft.composer.message).toBe('Create once');
  });
});
