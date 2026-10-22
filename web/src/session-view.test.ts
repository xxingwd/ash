import { afterEach, describe, expect, it } from 'vitest';
import { sessionViews, visitSession, messageInput, composerFromInput } from './session-view';

const project = { id: 'p', directory: '/project', name: null, archived: false };
afterEach(() => sessionViews.clear());
describe('visited session views', () => {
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
  it('creates local state only on visit and restores the same workspace and input', () => {
    expect(sessionViews.size).toBe(0);
    const a = visitSession('a', project);
    a.message = 'Unsent A';
    a.workspace.open({ kind: 'web', url: 'https://example.invalid' });
    const b = visitSession('b', project);
    expect(b.message).toBe('');
    expect(b.workspace.panels()).toHaveLength(3);
    expect(visitSession('a', project)).toBe(a);
    expect(visitSession('a', project).message).toBe('Unsent A');
    expect(sessionViews.size).toBe(2);
  });
  it('keeps draft identity and workspace when the host creates the session', () => {
    const draft = visitSession('destination', project, true);
    const workspace = draft.workspace;
    draft.message = 'Create once';
    expect(visitSession('destination', project)).toBe(draft);
    expect(draft.draft).toBe(false);
    expect(draft.workspace).toBe(workspace);
    expect(draft.message).toBe('Create once');
  });
});
