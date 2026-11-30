import { createEffect, createMemo, onCleanup, onMount, Show } from 'solid-js';
import { Conversation } from './conversation';
import { Composer, ConversationHeader } from './composer';
import { Notice } from './feedback';
import { subscriptions } from '../subscriptions';
import { createPaneBinding, SessionPaneContext, type PaneId, type PaneRefs } from '../session-context';
import { WorkspaceContext } from '../workspace-context';
import { projects, header, markSessionRead, type SessionRouteStatus } from '../store';
import type { SessionView } from '../session-view';
import { actions } from '../actions';
import { RpcError } from '../rpc';
import { SessionRouteFeedback } from './session-route-feedback';

export function SessionPane(props: {
  paneId: PaneId;
  target: () => SessionView | null;
  route?: SessionRouteStatus | null;
}) {
  let host!: HTMLDivElement;
  let frame = 0;
  const read = () => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const id = props.target()?.sessionId;
      if (id) markSessionRead(id);
    });
  };
  onMount(() => {
    const resize = new ResizeObserver(read);
    resize.observe(host);
    document.addEventListener('visibilitychange', read);
    window.addEventListener('focus', read);
    read();
    onCleanup(() => {
      resize.disconnect();
      document.removeEventListener('visibilitychange', read);
      window.removeEventListener('focus', read);
      cancelAnimationFrame(frame);
    });
  });
  createEffect(() => {
    projects.version();
    header.version();
    props.target();
    read();
  });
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
    void observation.ready.catch(() => {}); // The shared observation exposes its current failure.
    onCleanup(observation.release);
  });
  createEffect(() => {
    const id = sessionId();
    const error = id && subscriptions.sessionFailure(id);
    if (id && error instanceof RpcError && error.kind === 'NotFound')
      // The selection may have handed off the observation just before updating the URL.
      queueMicrotask(() => {
        if (sessionId() === id && subscriptions.sessionFailure(id) === error) actions.sessionUnavailable(id);
      });
  });
  const workspace = () => {
    const target = binding.target();
    return target.kind === 'empty' ? undefined : target.view.workspace;
  };
  return (
    <SessionPaneContext.Provider value={binding}>
      <WorkspaceContext.Provider value={workspace}>
        <div
          ref={host}
          data-session={sessionId() ?? undefined}
          data-ready={(() => {
            projects.version();
            return !!props.target()?.loaded;
          })()}
          class="conversation-pane"
          data-pane={props.paneId}
          data-shortcut-scope="conversation"
        >
          <ConversationHeader shell={props.paneId === 'primary'} />
          <Notice />
          <Show
            when={props.route}
            fallback={
              <>
                <Conversation />
                <Show when={!binding.readOnly()}>
                  <Composer />
                </Show>
              </>
            }
          >
            {(route) => <SessionRouteFeedback kind={route().kind} />}
          </Show>
        </div>
      </WorkspaceContext.Provider>
    </SessionPaneContext.Provider>
  );
}
