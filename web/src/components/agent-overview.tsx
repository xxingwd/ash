import { createEffect, createMemo, createSignal, For, on, Show, type Accessor, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { shortNumber } from '../format';
import { AshLogo } from './brand';
import { Icon, Spinner } from './icon';
import { IconButton } from './icon-button';
import { ResourceHeader } from './resource-header';
import { ScrollArea } from './scroll-area';
import { Tooltip, TooltipTrigger } from './tooltip';
import styles from './agent-overview.module.css';

export type AgentMember = { name: string; parent_id: string | null; phase: string };

type AgentStatus = {
  name: string;
  phase: string;
  busy: boolean;
  usage: { input_tokens: number; output_tokens: number };
  queued: number;
  failed: boolean;
};

export function AgentOverview(props: {
  sessionId: string | null;
  status: AgentStatus | undefined;
  loading: boolean;
  refresh?: JSX.Element;
  resume?: JSX.Element;
  children?: JSX.Element;
}) {
  return (
    <div class="agent-info-panel resource-pane">
      <ResourceHeader actions={props.refresh}>
        <span class="resource-path">会话概览</span>
      </ResourceHeader>
      <ScrollArea class="agent-info-body resource-scroll" tabIndex={0} aria-label="会话信息">
        <Show
          when={props.status}
          fallback={
            <Show
              when={props.sessionId === null}
              fallback={
                <Show when={props.loading}>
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
          {(status) => (
            <>
              <div class="agent-overview">
                <span class="agent-identity">
                  <AshLogo />
                  <span>{status().name || 'Ash'}</span>
                </span>
                <span class="agent-phase">
                  <Show when={status().busy}>
                    <Spinner />
                  </Show>
                  {status().phase}
                </span>
              </div>
              <div class="agent-meta">
                <span class="agent-meta-text">
                  {shortNumber(status().usage.input_tokens)} 入 · {shortNumber(status().usage.output_tokens)}{' '}
                  出<Show when={status().queued > 0}>{` · ${status().queued} 待执行`}</Show>
                </span>
                {props.resume}
              </div>
              <Show when={status().failed}>
                <p class="resource-error">上轮失败，重试会创建新输入。</p>
              </Show>
            </>
          )}
        </Show>
        {props.children}
      </ScrollArea>
    </div>
  );
}

export function AgentTree(props: {
  id: string;
  viewed: Accessor<string | null>;
  read: (id: string) => AgentMember | undefined;
  children: (id: string) => readonly string[];
  open: (id: string) => void;
  pin?: (id: string, name: string) => void;
}) {
  const view = createMemo(() => props.read(props.id));
  const children = createMemo(() => props.children(props.id));
  const label = () => view()?.name || 'Agent';
  const [expanded, setExpanded] = createSignal(true);
  const containsSelection = createMemo(() => {
    const selected = props.viewed();
    let parent = selected === null ? undefined : props.read(selected)?.parent_id;
    while (parent) {
      if (parent === props.id) return true;
      parent = props.read(parent)?.parent_id;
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
            classList={{ selected: props.id === props.viewed() }}
            aria-current={props.id === props.viewed() ? 'true' : undefined}
            onClick={() => props.open(props.id)}
          >
            <span>{label()}</span>
            <small>{view()?.phase}</small>
          </Button>
          <Show when={props.pin}>
            {(pin) => (
              <IconButton
                class="icon-button"
                aria-label={`固定 ${label()} 面板`}
                onClick={() => pin()(props.id, label())}
              >
                <Icon name="panel" />
              </IconButton>
            )}
          </Show>
        </div>
        <Collapsible.Content
          class={`agent-tree ${styles.content}`}
          role="group"
          aria-label={`${label()} 的子 Agent`}
          hidden={!expanded()}
        >
          <For each={children()}>
            {(id) => (
              <AgentTree
                id={id}
                viewed={props.viewed}
                read={props.read}
                children={props.children}
                open={props.open}
                pin={props.pin}
              />
            )}
          </For>
        </Collapsible.Content>
      </Collapsible>
    </Show>
  );
}
