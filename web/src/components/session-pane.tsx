import { createEffect, createMemo, onCleanup } from 'solid-js';
import { Conversation } from './conversation';
import { Composer, ConversationHeader } from './composer';
import { Notice } from './feedback';
import { subscriptions } from '../subscriptions';
import { setNotice } from '../overlays';
import { createPaneBinding, SessionPaneContext, type PaneId, type PaneRefs } from '../session-context';
import { WorkspaceContext } from '../workspace-context';
import type { SessionView } from '../session-view';

export function SessionPane(props: { paneId: PaneId; target: () => SessionView | null }) {
  const refs: PaneRefs = {};
  const binding = createPaneBinding({
    paneId: props.paneId,
    current: props.target,
    refs,
  });
  const sessionId = createMemo(() => props.target()?.sessionId ?? null);
  createEffect(() => {
    const id = sessionId();
    if (!id) return;
    const observation = subscriptions.retain({ kind: 'session', session_id: id });
    let disposed = false;
    void observation.ready.catch((error) => {
      if (!disposed) setNotice(String(error));
    });
    onCleanup(() => {
      disposed = true;
      observation.release();
    });
  });
  const workspace = () => {
    const target = binding.target();
    return target.kind === 'empty' ? undefined : target.view.workspace;
  };
  return (
    <SessionPaneContext.Provider value={binding}>
      <WorkspaceContext.Provider value={workspace}>
        <div class="conversation-pane" data-pane={props.paneId} data-shortcut-scope="conversation">
          <ConversationHeader shell={props.paneId === 'primary'} />
          <Notice />
          <Conversation />
          <Composer />
        </div>
      </WorkspaceContext.Provider>
    </SessionPaneContext.Provider>
  );
}
