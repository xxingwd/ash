import { createWorkspace } from './panels';
import type { Input, Project } from './protocol';
import type { BranchRequest, CopyRequest } from './store';

type ComposerAttachment =
  { kind: 'image'; media_type: string; data: string } | { kind: 'file'; name: string; text: string };

const fileMarker = '文件：';

function fileAttachment(text: string): Extract<ComposerAttachment, { kind: 'file' }> | undefined {
  if (!text.startsWith(fileMarker)) return;
  const split = text.indexOf('\n');
  if (split <= fileMarker.length) return;
  return { kind: 'file', name: text.slice(fileMarker.length, split), text: text.slice(split + 1) };
}

export function messageInput(message: string, attachments: readonly ComposerAttachment[]): Input {
  const content: Input['content'] = [];
  if (message.trim()) content.push({ kind: 'text', text: message });
  for (const attachment of attachments) {
    if (attachment.kind === 'file')
      content.push({ kind: 'text', text: `${fileMarker}${attachment.name}\n${attachment.text}` });
    else content.push({ kind: 'image', media_type: attachment.media_type, data: attachment.data });
  }
  return { content };
}

/** Inverse of messageInput. A typed message that itself uses the file marker is not distinguished. */
export function composerFromInput(input: Input): { message: string; attachments: ComposerAttachment[] } {
  const texts: string[] = [];
  const attachments: ComposerAttachment[] = [];
  for (const part of input.content) {
    if (part.kind === 'image') attachments.push(part);
    else {
      const file = fileAttachment(part.text);
      if (file) attachments.push(file);
      else texts.push(part.text);
    }
  }
  return { message: texts.join('\n'), attachments };
}

export type SessionActionKind =
  'fork' | 'edit' | 'regenerate' | 'select' | 'cancel' | 'compact' | 'stop' | 'resume';

/** Concurrent send and model changes stay separate; exclusive actions share one ticket. */
export type InFlight = {
  send: object | null;
  model: object | null;
  action: { kind: SessionActionKind; ticket: object } | null;
};

function createInFlight(): InFlight {
  return { send: null, model: null, action: null };
}

function createLocalState() {
  return {
    message: '',
    attachments: [] as ComposerAttachment[],
    uncertain: null as { id: string; session: string; branch: string; text: string; input: Input } | null,
    pendingCopy: null as CopyRequest | null,
    pendingBranch: null as BranchRequest | null,
    inflight: createInFlight(),
    loaded: false,
  };
}
export type SessionView = ReturnType<typeof createSessionView>;
function createSessionView(id: string, project: Project, draft: boolean) {
  return {
    ...createLocalState(),
    id,
    projectId: project.id,
    draft,
    workspace: createWorkspace(id, project.directory),
  };
}

/** Only visited sessions have local state. Canonical server facts remain in Projection. */
export const sessionViews = new Map<string, SessionView>();
export function visitSession(id: string, project: Project, draft = false) {
  let view = sessionViews.get(id);
  if (!view) {
    view = createSessionView(id, project, draft);
    sessionViews.set(id, view);
  }
  if (!draft) view.draft = false;
  return view;
}

export function beginAction(view: SessionView, kind: SessionActionKind, replace = false) {
  if (view.inflight.action && !replace) return null;
  const ticket = {};
  view.inflight.action = { kind, ticket };
  return ticket;
}

export function endAction(view: SessionView, ticket: object) {
  if (view.inflight.action?.ticket === ticket) view.inflight.action = null;
}

export function draftStorageKey(view: SessionView) {
  return `ash.draft.${view.draft ? view.projectId : view.id}`;
}
