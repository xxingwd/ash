import { createContext, useContext } from 'solid-js';
import { messageDomId, paneDomId, readingFor, type PaneReading } from './pane-state';
import { targetFrom, type PaneId, type PaneTarget } from './pane-target';
import type { SessionView } from './session-view';
import { facts, header, projectRegistry } from './store';

export type { PaneId };

export type PaneRefs = {
  host?: HTMLElement;
  input?: HTMLTextAreaElement;
};

export type PaneBinding = {
  paneId: PaneId;
  domId: (name: string) => string;
  messageDomId: (id: string) => string;
  target: () => PaneTarget;
  reading: () => PaneReading;
  refs: PaneRefs;
};

export const SessionPaneContext = createContext<PaneBinding>();

export function usePane(): PaneBinding {
  const binding = useContext(SessionPaneContext);
  if (!binding) throw new Error('会话组件必须放在 SessionPane 中');
  return binding;
}

export function createPaneBinding(options: {
  paneId: PaneId;
  current: () => SessionView | null;
  refs: PaneRefs;
}): PaneBinding {
  const target = () => {
    header.version();
    const view = options.current();
    return targetFrom(
      view,
      view ? (projectRegistry.get(view.projectId) ?? null) : null,
      view && view.sessionId !== null ? (facts.sessions.get(view.sessionId) ?? null) : null,
    );
  };
  return {
    paneId: options.paneId,
    domId: (name) => paneDomId(options.paneId, name),
    messageDomId: (id) => messageDomId(options.paneId, id),
    target,
    reading: () => {
      const view = options.current();
      return readingFor(options.paneId, view?.key ?? '');
    },
    refs: options.refs,
  };
}
