import { createContext, useContext } from 'solid-js';
import { itemDomId, paneDomId, readingFor, type PaneReading } from './pane-state';
import { targetFrom, type PaneId, type PaneTarget } from './pane-target';
import type { SessionView } from './session-view';
import { facts, header, isExternalBotSession, projectRegistry } from './store';

export type { PaneId };

export type PaneRefs = {
  host?: HTMLElement;
  input?: HTMLTextAreaElement;
};

export type PaneBinding = {
  paneId: PaneId;
  active?: () => boolean;
  domId: (name: string) => string;
  itemDomId: (id: string) => string;
  target: () => PaneTarget;
  reading: () => PaneReading;
  readOnly: () => boolean;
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
  active?: () => boolean;
}): PaneBinding {
  const target = () => {
    header.version();
    const view = options.current();
    return targetFrom(
      view,
      view ? (projectRegistry.get(view.projectId) ?? view.project) : null,
      view && view.sessionId !== null ? (facts.sessions.get(view.sessionId) ?? null) : null,
    );
  };
  return {
    paneId: options.paneId,
    active: options.active,
    domId: (name) => paneDomId(options.paneId, name),
    itemDomId: (id) => itemDomId(options.paneId, id),
    target,
    readOnly: () => {
      header.version();
      return isExternalBotSession(options.current()?.sessionId);
    },
    reading: () => {
      const view = options.current();
      return readingFor(options.paneId, view?.key ?? '');
    },
    refs: options.refs,
  };
}
