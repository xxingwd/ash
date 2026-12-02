import { facts } from './state';
import 'fake-indexeddb/auto';
import { openDB } from 'idb';
import { readRecovery, writeRecovery, type RecoveryKind, type RecoveryValues } from './recovery';
import { afterEach, describe, expect, it } from 'vite-plus/test';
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
  saveStart,
} from './session-view';

const project = { id: 'p', directory: '/project', name: null, archived: false };
afterEach(async () => {
  const db = await openDB('ash-recovery', 1, {
    upgrade(database) {
      database.createObjectStore('recovery');
    },
  });
  await db.clear('recovery');
  db.close();
  projectViews.clear();
  sessionViews.clear();
});
async function seed<K extends RecoveryKind>(kind: K, target: string, value: RecoveryValues[K]) {
  await writeRecovery(await readRecovery(kind, target), value);
}

describe('visited session views', () => {
  it('keeps one new-session input per project and persists it without a session id', async () => {
    const input = await visitProject(project);
    input.setComposer('message', 'Unsent input');
    await saveInput(input);
    expect(input.sessionId).toBeNull();
    expect(input.target()).toEqual({ kind: 'project' });
    expect(input.workspace.find('info')?.spec).toMatchObject({ sessionId: null });
    expect(await visitProject(project)).toBe(input);
    expect((await visitProject({ ...project, id: 'other-project' })).composer.message).toBe('');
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
    const pending = {
      id: 'message',
      session: 'a',
      branch: 'a-branch',
      text: 'Unconfirmed input',
      input: messageInput('Unconfirmed input', []),
      mode: 'steer',
    } as const;
    const copy = { source_session_id: 'a', session_id: 'copy' };
    await seed('uncertain', 'a', pending);
    await seed('copy', 'a', copy);
    const view = await visitSession('a', project);
    expect(view.composer.message).toBe('Unconfirmed input');
    expect(view.uncertain).toEqual(pending);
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
  it('does not use a pending creation draft for another session', async () => {
    await seed('create', 'p', {
      session_id: 'creating',
      project_id: 'p',
      model: 'fixture/coding',
      input_item_id: 'first',
      input: messageInput('First', []),
    });
    await seed('input', 'p/', { text: 'Creating session', attachments: [] });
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
  it('keeps the saved project draft across duplicate deletion notifications for an unvisited creation', async () => {
    await seed('create', 'p', {
      session_id: 'deleted-creation',
      project_id: 'p',
      model: 'fixture/coding',
      input_item_id: 'first',
      input: messageInput('First', []),
    });
    await seed('input', 'p/', { text: 'Pending creation', attachments: [] });
    await Promise.all([
      forgetSessionInput('deleted-creation', project.id),
      forgetSessionInput('deleted-creation'),
    ]);
    const database = await openDB('ash-recovery', 1);
    try {
      expect(await database.get('recovery', 'ash.create.p')).toMatchObject({ value: null });
      expect(await database.get('recovery', 'ash.input.p/')).toMatchObject({
        value: { text: 'Pending creation', attachments: [] },
      });
    } finally {
      database.close();
    }
  });
  it('attaches the content already used by direct reads before the draft loads', async () => {
    const content = facts.content('early-read');
    content.observe();
    const scope = content.sessionScope;
    expect(sessionViews.has('early-read')).toBe(false);
    const view = await visitSession('early-read', project);
    expect(view.content).toBe(content);
    expect(view.content?.sessionScope).toBe(scope);
    expect(view.details).toBe(content.details);
    expect((await visitSession('early-read', project)).content).toBe(content);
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
    const draft = await visitProject(project);
    const workspace = draft.workspace;
    draft.setComposer({ message: 'Create once', attachments: [] });
    const request = {
      session_id: 'destination',
      project_id: project.id,
      model: 'fixture/coding',
      input_item_id: 'first',
      input: messageInput('Previous input', []),
    };
    await saveStart(draft, request);
    await completeSession(draft, 'destination', request);
    expect(await visitSession('destination', project)).toBe(draft);
    expect(draft.sessionId).toBe('destination');
    expect(draft.workspace).toBe(workspace);
    expect(draft.composer.message).toBe('Create once');
  });
});
