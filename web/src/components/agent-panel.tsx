import styles from './agent-panel.module.css';
import { InputDetail, sourceId } from './input-detail';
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
  messages,
  openedProject,
  projectRegistry,
  ui,
  phaseLabel,
  isExternalBotSession,
} from '../store';
import { actions } from '../actions';
import { creationOrder } from '../session-order';
import { formatLocalTime } from '../time';
import { rpc } from '../rpc';
import { openPanel } from '../inspector';

import { shortNumber } from '../format';
import { setNotice } from '../overlays';
import { subscriptions } from '../subscriptions';
import { BotInformation } from './bots';

function AgentTree(props: {
  id: string;
  viewed: string | null;
  family: () => ReadonlyMap<string, readonly string[]>;
  open: (id: string) => void;
}) {
  const workspace = useWorkspace();
  const view = createMemo(() => {
    agents.version();
    return facts.sessions.get(props.id);
  });
  const children = () => props.family().get(props.id) ?? [];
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
            {(id) => <AgentTree id={id} viewed={props.viewed} family={props.family} open={props.open} />}
          </For>
        </Collapsible.Content>
      </Collapsible>
    </Show>
  );
}

function SentMessages(props: { ids: readonly string[]; observed: string; open: (id: string) => void }) {
  let list: HTMLDivElement | undefined;
  createEffect(() => {
    void props.ids;
    if (!list) return;
    const height = [...list.querySelectorAll('.agent-message')]
      .slice(0, 3)
      .reduce((sum, item) => sum + (item instanceof HTMLElement ? item.offsetHeight : 0), 0);
    if (height) list.style.maxHeight = `${height}px`;
  });
  return (
    <ScrollArea class="agent-sent-messages" ref={list}>
      <For each={props.ids}>
        {(id) => <CollaborationMessage id={id} observed={props.observed} open={props.open} />}
      </For>
    </ScrollArea>
  );
}

function AgentSent(props: {
  id: string;
  ids: readonly string[];
  observed: string;
  open: (id: string) => void;
}) {
  const view = createMemo(() => {
    agents.version();
    return facts.sessions.get(props.id);
  });
  const label = () => view()?.name || 'Agent';
  const [expanded, setExpanded] = createSignal(true);
  return (
    <Show when={view() && props.ids.length}>
      <Collapsible
        class="agent-sent"
        data-sent={props.id}
        open={expanded()}
        onOpenChange={setExpanded}
        forceMount
      >
        <Collapsible.Trigger
          class={`agent-sent-row ${styles.toggle}`}
          aria-label={`${expanded() ? '收起' : '展开'} ${label()} 的消息`}
        >
          <Icon name="chevron" />
          <span>{label()}</span>
        </Collapsible.Trigger>
        <Collapsible.Content class={styles.content} hidden={!expanded()}>
          <SentMessages ids={props.ids} observed={props.observed} open={props.open} />
        </Collapsible.Content>
      </Collapsible>
    </Show>
  );
}

function CollaborationMessage(props: { id: string; observed: string; open: (id: string) => void }) {
  const [expanded, setExpanded] = createSignal(false);
  const initial = facts.communications.get(props.id)!;
  const entry = createMemo(() => {
    messages.version();
    return facts.communications.get(props.id) ?? initial;
  });
  const sender = () => sourceId(entry().source) ?? undefined;
  const name = (id: string | undefined) => {
    agents.version();
    return id ? facts.sessions.get(id)?.name || 'Agent' : 'Agent';
  };
  const preview = () => entry().text.replace(/\s+/g, ' ').trim();
  return (
    <Collapsible
      class="agent-message"
      data-communication={entry().id}
      open={expanded()}
      onOpenChange={setExpanded}
    >
      <div class="agent-route">
        <Button
          class="agent-route-end"
          title={name(sender())}
          onClick={() => {
            const from = sender();
            if (from) props.open(from);
          }}
        >
          {name(sender())}
        </Button>
        <Icon name="right" />
        <Button
          class="agent-route-end"
          title={name(entry().session_id)}
          onClick={() => props.open(entry().session_id)}
        >
          {name(entry().session_id)}
        </Button>
        <span class="agent-route-status" title={formatLocalTime(new Date(entry().created_at))}>
          {formatLocalTime(new Date(entry().created_at))}
        </span>
      </div>
      <Collapsible.Trigger class="agent-preview" aria-label="查看完整消息" title={preview()}>
        {preview() || '查看消息'}
      </Collapsible.Trigger>
      <Collapsible.Content>
        <Show when={expanded()}>
          <InputDetail observed={props.observed} sessionId={entry().session_id} itemId={entry().id} />
        </Show>
      </Collapsible.Content>
    </Collapsible>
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
  const botId = createMemo(() => {
    header.version();
    if (!props.showBotInfo || ui.surface.kind !== 'bots' || !props.sessionId) return undefined;
    return ui.surface.rootId;
  });
  const readOnly = () => {
    header.version();
    return isExternalBotSession(props.sessionId);
  };
  const family = createMemo(() => {
    agents.version();
    const root = session()?.root_id;
    const children = new Map<string, string[]>();
    const roots: string[] = [];
    const members = [...facts.sessions.values()]
      .filter((item) => item.root_id === root && !item.archived)
      .sort(creationOrder);
    for (const item of members) {
      if (!item.parent_id) roots.push(item.id);
      else {
        const list = children.get(item.parent_id);
        if (list) list.push(item.id);
        else children.set(item.parent_id, [item.id]);
      }
    }
    return { roots, children };
  });
  const entries = createMemo(() => {
    messages.version();
    agents.version();
    const viewed = session()?.id;
    return [...facts.communications.values()]
      .filter((entry) => {
        const source = sourceId(entry.source);
        return (
          !!source &&
          !!viewed &&
          (entry.session_id === viewed || source === viewed) &&
          facts.sessions.has(entry.session_id) &&
          facts.sessions.has(source)
        );
      })
      .map((entry) => entry.id);
  });
  const sent = createMemo(() => {
    const grouped = new Map<string, string[]>();
    for (const id of entries()) {
      const entry = facts.communications.get(id);
      const sender = entry && sourceId(entry.source);
      if (!sender) continue;
      const list = grouped.get(sender);
      if (list) list.push(id);
      else grouped.set(sender, [id]);
    }
    return grouped;
  });
  const senders = createMemo(() => {
    const order: string[] = [];
    const visit = (id: string) => {
      if (sent().has(id)) order.push(id);
      for (const child of family().children.get(id) ?? []) visit(child);
    };
    for (const id of family().roots) visit(id);
    return order;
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
  const [loadingMessages, setLoadingMessages] = createSignal(false);
  const earlier = () => {
    messages.version();
    return props.sessionId ? facts.communicationBefore.get(props.sessionId) : null;
  };
  const loadMessages = async () => {
    if (!props.sessionId || !earlier() || loadingMessages()) return;
    setLoadingMessages(true);
    try {
      await subscriptions.communications(props.sessionId, earlier() ?? null);
    } catch (error) {
      setNotice(error instanceof Error ? error.message : String(error));
    } finally {
      setLoadingMessages(false);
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
            <div class="resource-blank">
              <Icon name="workflow" />
              <span>开始会话后，在这里查看执行状态</span>
            </div>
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
        <Show when={family().roots.length}>
          <section aria-label="协作成员">
            <For each={family().roots}>
              {(id) => (
                <AgentTree id={id} viewed={props.sessionId} family={() => family().children} open={open} />
              )}
            </For>
          </section>
        </Show>
        <Show when={senders().length}>
          <section class="agent-sent-list" aria-label="协作消息">
            <For each={senders()}>
              {(id) => (
                <AgentSent id={id} ids={sent().get(id) ?? []} observed={props.sessionId!} open={open} />
              )}
            </For>
          </section>
        </Show>
        <Show when={earlier()}>
          <Button class="text-button" disabled={loadingMessages()} onClick={loadMessages}>
            {loadingMessages() ? '读取中…' : '更早的协作消息'}
          </Button>
        </Show>
        <Show when={botId()} keyed>
          {(id) => <BotInformation botId={id} sessionRootId={session()?.root_id ?? props.sessionId ?? id} />}
        </Show>
      </ScrollArea>
    </div>
  );
}
