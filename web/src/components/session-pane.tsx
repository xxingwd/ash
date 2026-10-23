import { Button } from '@kobalte/core/button';
import { createEffect, createMemo, onCleanup, Show, Suspense, type JSX } from 'solid-js';
import { actions } from '../actions';
import { Conversation } from './conversation';
import { Composer, ConversationHeader } from './composer';
import { Icon } from './icon';
import { Notice } from './feedback';
import { NotificationPrompt } from './notification-prompt';
import { subscriptions } from '../subscriptions';
import { setNotice } from '../overlays';
import {
  createPaneBinding,
  SessionPaneProvider,
  usePane,
  type PaneId,
  type PaneRefs,
} from '../session-context';
import { readingFor } from '../pane-state';
import { viewOf } from '../pane-target';
import { WorkspaceContext } from '../workspace-context';
import { ResourceHost, type PreviewTarget } from '../inspector';
import type { SessionView } from '../session-view';
import { header, interactionLocked } from '../store';
import { PanelContent } from './panel-plugins';
import type { Workspace } from '../panels';

function openResource(workspace: Workspace, target: PreviewTarget) {
  switch (target.kind) {
    case 'file':
      return workspace.open({
        kind: 'explorer',
        directory: target.directory,
        path: target.path,
        line: target.line,
      });
    case 'url':
      return workspace.open({ kind: 'web', url: target.url });
    case 'git':
    case 'edit':
      return workspace.open({ kind: 'diff', target });
  }
}

export function SessionPane(props: {
  paneId: PaneId;
  target: () => SessionView | null;
  toolbar?: JSX.Element;
}) {
  const refs: PaneRefs = {};
  const binding = createMemo(() =>
    createPaneBinding({
      paneId: props.paneId,
      current: props.target,
      refs,
    }),
  );
  const sessionId = createMemo(() => {
    const view = props.target();
    return view && !view.draft ? view.id : null;
  });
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
    const target = binding().target();
    return target.kind === 'empty' ? undefined : target.view.workspace;
  };
  const detail = createMemo(() => {
    header.version();
    const current = workspace();
    if (!current || props.paneId !== 'preview') return;
    return current.panels().find((item) => item.id === current.active() && !item.fixed);
  });
  const host = (target: PreviewTarget) => {
    const current = workspace();
    if (current) openResource(current, target);
    header.publish();
  };
  const scrollToBottom = () => {
    const view = viewOf(binding().target());
    if (!view) return;
    const reading = readingFor(props.paneId, view.id);
    reading.following = true;
    if (refs.host) refs.host.scrollTop = refs.host.scrollHeight;
    refs.scrollButton?.classList.add('hidden');
  };
  return (
    <SessionPaneProvider binding={binding}>
      <WorkspaceContext.Provider value={workspace}>
        <ResourceHost.Provider value={props.paneId === 'preview' ? host : undefined}>
          <div class="conversation-pane" data-pane={props.paneId} data-shortcut-scope="conversation">
            <ConversationHeader shell={props.paneId === 'primary'} />
            <Show when={props.paneId === 'primary'}>
              <NotificationPrompt />
            </Show>
            <Notice />
            <div class="pane-toolbar">
              {props.toolbar}
              <RootActions />
            </div>
            <div class="transcript-frame">
              <Conversation />
              <Button
                ref={(element) => {
                  refs.scrollButton = element;
                }}
                onClick={scrollToBottom}
                id={binding().domId('scroll-bottom')}
                class="scroll-bottom hidden"
                type="button"
                aria-label="回到底部"
              >
                <Icon name="down" />
              </Button>
            </div>
            <Show when={detail()}>
              {(panel) => (
                <section class="preview-resource" aria-label="预览资源">
                  <div class="preview-resource-bar">
                    <span>资源</span>
                    <Button
                      class="icon-button"
                      type="button"
                      aria-label="关闭资源"
                      onClick={() => {
                        workspace()?.close(panel().id);
                        header.publish();
                      }}
                    >
                      <Icon name="close" />
                    </Button>
                  </div>
                  <Suspense>
                    <PanelContent panel={panel()} active />
                  </Suspense>
                </section>
              )}
            </Show>
            <Composer />
          </div>
        </ResourceHost.Provider>
      </WorkspaceContext.Provider>
    </SessionPaneProvider>
  );
}

function RootActions() {
  const pane = usePane();
  const state = createMemo(() => {
    header.version();
    const target = pane.target();
    const facts = target.kind === 'session' ? target.session : null;
    const view = target.kind === 'empty' ? null : target.view;
    return {
      visible: !!facts && !facts.stopping,
      stop: !!facts?.active_message_id || !!facts?.queued,
      resume: !!facts && !facts.dispatch_enabled && facts.queued > 0 && !facts.active_message_id,
      busy: interactionLocked(view),
      origin: view ? { paneId: pane.paneId, view } : null,
    };
  });
  return (
    <Show when={state().visible && (state().stop || state().resume)}>
      <div class="root-actions">
        <Show when={state().stop}>
          <Button
            type="button"
            class="secondary-button"
            disabled={state().busy}
            onClick={() => {
              const origin = state().origin;
              if (origin) actions.rootAction('stop', origin);
            }}
          >
            停止整组
          </Button>
        </Show>
        <Show when={state().resume}>
          <Button
            type="button"
            class="secondary-button"
            disabled={state().busy}
            onClick={() => {
              const origin = state().origin;
              if (origin) actions.rootAction('resume', origin);
            }}
          >
            继续整组
          </Button>
        </Show>
      </div>
    </Show>
  );
}
