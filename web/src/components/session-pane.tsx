import { children, createEffect, createMemo, mapArray, onCleanup, onMount, Show } from 'solid-js';
import { Conversation } from './conversation';
import { Composer, ConversationHeader } from './composer';
import { Notice } from './feedback';
import { subscriptions } from '../subscriptions';
import { createPaneBinding, SessionPaneContext, type PaneId, type PaneRefs } from '../session-context';
import { WorkspaceContext } from '../workspace-context';
import { facts, projects, header, markSessionRead, type SessionRouteStatus } from '../store';
import type { SessionView } from '../session-view';
import { actions } from '../actions';
import { RpcError } from '../rpc';
import { SessionRouteFeedback } from './session-route-feedback';

const recentTranscriptLimit = 6;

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
  const selected = createMemo(() => (props.route ? null : props.target()));
  const recent = createMemo<SessionView[]>((previous) => {
    projects.version();
    const current = selected();
    const valid = previous.filter(
      (view) =>
        view !== current &&
        view.loaded &&
        !view.disposed &&
        facts.sessionPresence(view.sessionId!) !== 'deleted',
    );
    return current?.sessionId && !current.disposed
      ? [current, ...valid].slice(0, recentTranscriptLimit)
      : valid;
  }, []);
  // mapArray owns the retained roots; only the selected root's DOM is inserted into the pane.
  const transcripts = mapArray(recent, (view) => {
    const active = () => selected() === view;
    const transcript = createPaneBinding({ paneId: props.paneId, current: () => view, refs: {}, active });
    createEffect(() => {
      const id = view.sessionId!;
      const observation = subscriptions.retain({ kind: 'session', session_id: id });
      void observation.ready.catch(() => {}); // The shared observation exposes its current failure.
      onCleanup(observation.release);
    });
    const element = children(() => (
      <SessionPaneContext.Provider value={transcript}>
        <WorkspaceContext.Provider value={() => view.workspace}>
          <Conversation />
        </WorkspaceContext.Provider>
      </SessionPaneContext.Provider>
    ));
    return { view, element };
  });
  const activeTranscript = createMemo(() => transcripts().find(({ view }) => view === selected()));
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
          {activeTranscript()?.element()}
          <Show when={!activeTranscript() && !props.route}>
            <Conversation />
          </Show>
          <Show
            when={props.route}
            fallback={
              <Show when={!binding.readOnly()}>
                <Composer />
              </Show>
            }
          >
            {(route) => <SessionRouteFeedback kind={route().kind} />}
          </Show>
        </div>
      </WorkspaceContext.Provider>
    </SessionPaneContext.Provider>
  );
}
