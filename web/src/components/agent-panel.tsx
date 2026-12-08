import styles from './agent-panel.module.css';
import { useWorkspace } from '../workspace-context';
import { ResourceHeader } from './resource-header';
import { createEffect, createMemo, createSignal, on, onCleanup, For, Show } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { ScrollArea } from './scroll-area';
import { AshLogo } from './brand';
import { Icon, Spinner } from './icon';
import { IconButton } from './icon-button';
import { Tooltip, TooltipTrigger } from './tooltip';
import {
  facts,
  agents,
  header,
  openedProject,
  projectRegistry,
  projects,
  sessionChildren,
  ui,
  phaseLabel,
  isExternalBotSession,
} from '../store';
import { actions } from '../actions';
import { createDelayedLoading } from '../delayed-loading';
import { creationOrder } from '../session-order';
import { rpc } from '../rpc';
import { openPanel } from '../inspector';

import { shortNumber } from '../format';
import { setNotice } from '../overlays';
import { BotInformation } from './bots';

function AgentTree(props: { id: string; viewed: string | null; root: string; open: (id: string) => void }) {
  const workspace = useWorkspace();
  const view = createMemo(() => {
    agents.version();
    return facts.sessions.get(props.id);
  });
  const children = createMemo(() =>
    sessionChildren(props.id)
      .map((id) => facts.sessions.get(id)!)
      .filter((session) => session.root_id === props.root)
      .sort(creationOrder)
      .map((session) => session.id),
  );
  const label = () => view()?.name || 'Agent';
  const [expanded, setExpanded] = createSignal(true);
  const containsSelection = createMemo(() => {
    agents.version();
    let current = props.viewed === null ? undefined : facts.sessions.get(props.viewed);
    while (current?.parent_id) {
      if (current.parent_id === props.id) return true;
      current = facts.sessions.get(current.parent_id);
    }
    return false;
  });
  createEffect(
    on(containsSelection, (value) => {
      if (value) setExpanded(true);
    }),
  );
  return (
    <Show when={view()}>
      <Collapsible
        class="agent-fold"
        data-collaboration={props.id}
        open={expanded()}
        onOpenChange={setExpanded}
        forceMount
      >
        <div class="agent-member">
          <Show when={children().length} fallback={<span class="agent-fold-gap" />}>
            <Tooltip content={`${expanded() ? '收起' : '展开'}子 Agent`}>
              <TooltipTrigger
                as={Collapsible.Trigger}
                class={`icon-button agent-fold-toggle ${styles.toggle}`}
                type="button"
                aria-label={`${expanded() ? '收起' : '展开'} ${label()}`}
              >
                <Icon name="chevron" />
              </TooltipTrigger>
            </Tooltip>
          </Show>
          <Button
            class="agent-row"
            classList={{ selected: props.id === props.viewed }}
            onClick={() => props.open(props.id)}
          >
            <span>{label()}</span>
            <small>{phaseLabel(view())}</small>
          </Button>
          <IconButton
            class="icon-button"
            aria-label={`固定 ${label()} 面板`}
            onClick={() =>
              openPanel(workspace(), {
                kind: 'agent',
                sessionId: props.id,
                name: label(),
              })
            }
          >
            <Icon name="panel" />
          </IconButton>
        </div>
        <Collapsible.Content
          class={`agent-tree ${styles.content}`}
          role="group"
          aria-label={`${label()} 的子 Agent`}
          hidden={!expanded()}
        >
          <For each={children()}>
            {(id) => <AgentTree id={id} viewed={props.viewed} root={props.root} open={props.open} />}
          </For>
        </Collapsible.Content>
      </Collapsible>
    </Show>
  );
}

export function AgentPanel(props: {
  sessionId: string | null;
  select?: (id: string) => void;
  showBotInfo?: boolean;
}) {
  const session = createMemo(() => {
    agents.version();
    return props.sessionId === null ? undefined : facts.sessions.get(props.sessionId);
  });
  const loading = createDelayedLoading(() => props.sessionId !== null && !session());
  const botId = createMemo(() => {
    header.version();
    if (!props.showBotInfo || ui.surface.kind !== 'bots' || !props.sessionId) return undefined;
    return ui.surface.rootId;
  });
  const readOnly = () => {
    header.version();
    return isExternalBotSession(props.sessionId);
  };
  const root = createMemo(() => {
    projects.version();
    const rootId = session()?.root_id;
    const member = rootId && facts.sessions.get(rootId);
    return member && !member.archived ? member.id : undefined;
  });
  const open = (id: string) => {
    if (props.select) {
      props.select(id);
      return;
    }
    const target = facts.sessions.get(id);
    if (!target) return;
    const current = openedProject();
    const project = target.project_id === current?.id ? current : projectRegistry.get(target.project_id);
    if (project && !project.archived) actions.navigate(project, id);
  };
  let disposed = false;
  onCleanup(() => {
    disposed = true;
  });
  const [resuming, setResuming] = createSignal(false);
  const resume = async () => {
    if (resuming() || readOnly() || !session()) return;
    setResuming(true);
    try {
      await rpc.call('session/resume', { root_id: session()!.root_id });
    } catch (e) {
      if (!disposed) setNotice(String(e));
    } finally {
      setResuming(false);
    }
  };
  return (
    <div class="agent-info-panel resource-pane">
      <ResourceHeader
        actions={
          <IconButton class="icon-button" aria-label="刷新状态" onClick={() => actions.refresh()}>
            <Icon name="refresh" />
          </IconButton>
        }
      >
        <span class="resource-path">会话概览</span>
      </ResourceHeader>
      <ScrollArea class="agent-info-body resource-scroll" tabIndex={0} aria-label="会话信息">
        <Show
          when={session()}
          fallback={
            <Show
              when={props.sessionId === null}
              fallback={
                <Show when={loading()}>
                  <div class="resource-blank" role="status">
                    <Spinner />
                    <span>正在加载会话概览…</span>
                  </div>
                </Show>
              }
            >
              <div class="resource-blank">
                <Icon name="workflow" />
                <span>开始会话后，在这里查看执行状态</span>
              </div>
            </Show>
          }
        >
          {(view) => (
            <>
              <div class="agent-overview">
                <span class="agent-identity">
                  <AshLogo />
                  <span>{view().name || 'Ash'}</span>
                </span>
                <span class="agent-phase">
                  <Show when={view().active_turn_id}>
                    <Spinner />
                  </Show>
                  {phaseLabel(view())}
                </span>
              </div>
              <div class="agent-meta">
                <span class="agent-meta-text">
                  {shortNumber(view().usage.input_tokens)} 入 · {shortNumber(view().usage.output_tokens)} 出
                  <Show when={view().queued > 0}>{` · ${view().queued} 待执行`}</Show>
                </span>
                <Show when={!readOnly() && view().queued > 0 && !view().active_turn_id}>
                  <IconButton
                    class="icon-button"
                    onClick={resume}
                    disabled={resuming()}
                    aria-busy={resuming()}
                    aria-label="继续待执行输入"
                  >
                    <Icon name="right" />
                  </IconButton>
                </Show>
              </div>
              <Show when={view().last_result?.kind === 'failed'}>
                <p class="resource-error">上轮失败，重试会创建新输入。</p>
              </Show>
            </>
          )}
        </Show>
        <Show when={root()} keyed>
          {(id) => (
            <section aria-label="协作成员">
              <AgentTree id={id} viewed={props.sessionId} root={id} open={open} />
            </section>
          )}
        </Show>
        <Show when={botId()} keyed>
          {(id) => <BotInformation botId={id} sessionRootId={session()?.root_id ?? props.sessionId ?? id} />}
        </Show>
      </ScrollArea>
    </div>
  );
}
