import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { createSignal, createMemo, For, Show, type Accessor } from 'solid-js';
import type { bindSession } from '../session-client';
import type { QueuePage } from '../session-wire';
import type { RpcClient } from '../rpc-client';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import { InputLead } from './input-detail';
import { ScrollArea } from './scroll-area';

export function PendingInputs(props: {
  rpc: RpcClient;
  binding: ReturnType<typeof bindSession>;
  agentName: (id: string) => string | undefined;
  enabled: Accessor<boolean>;
  command: (method: string, params: object) => Promise<void>;
  withdraw: (item: string) => Promise<void>;
  withdrawalEnabled: Accessor<boolean>;
}) {
  const state = () => props.binding.state();
  const queue = () => state()?.queue;
  const [page, setPage] = createSignal<{
    watch: number;
    version: string;
    data?: QueuePage;
    error?: string;
  }>();
  const [loading, setLoading] = createSignal(false);
  const [expanded, setExpanded] = createSignal(true);
  const currentPage = () => {
    const value = page();
    return value && value.watch === props.rpc.identity() && value.version === queue()?.version
      ? value
      : undefined;
  };
  const entries = createMemo(() => [...(queue()?.entries ?? []), ...(currentPage()?.data?.entries ?? [])]);
  const cursor = () => (currentPage()?.data ?? queue())?.next;
  const error = () => currentPage()?.error;

  async function more() {
    const current = state(),
      after = cursor(),
      watch = props.rpc.identity();
    if (!current || !after || watch === undefined || !props.binding.ready() || loading()) return;
    const { id: session_id, selected_branch_id: branch_id } = current.session;
    const { version } = current.queue;
    const previous = currentPage()?.data;
    setLoading(true);
    setPage({ watch, version, data: previous });
    const matches = () =>
      props.binding.ready() && props.rpc.identity() === watch && queue()?.version === version;
    try {
      const data = await props.rpc.call<QueuePage>('session/queue', {
        session_id,
        branch_id,
        version,
        after,
      });
      if (matches() && data.version === version)
        setPage({
          watch,
          version,
          data: { ...data, entries: [...(previous?.entries ?? []), ...data.entries] },
        });
    } catch (error) {
      if (matches())
        setPage({
          watch,
          version,
          data: previous,
          error: error instanceof Error ? error.message : String(error),
        });
    } finally {
      setLoading(false);
    }
  }

  return (
    <Show when={queue()?.total}>
      <section class="pending-inputs" aria-label="待执行消息">
        <Collapsible class="pending-collapse" open={expanded()} onOpenChange={setExpanded} forceMount>
          <Collapsible.Trigger
            class="pending-heading"
            aria-label={`${expanded() ? '收起' : '展开'}待执行消息`}
          >
            <Icon name="queue" />
            <span>待执行</span>
            <span class="pending-count">{queue()?.total}</span>
            <Icon name="chevron" class="pending-chevron" />
          </Collapsible.Trigger>
          <Collapsible.Content class="pending-list-container" hidden={!expanded()}>
            <ScrollArea class="pending-list" aria-label="待执行消息列表">
              <ol class="pending-list-items">
                <For each={entries().map(({ id }) => id)}>
                  {(id, index) => {
                    const entry = () => entries().find((item) => item.id === id)!;
                    const text = () =>
                      entry()
                        .content.map((part) => (part.kind === 'text' ? part.text : '[图片]'))
                        .join(' ');
                    const user = () => entry().source.kind === 'user';
                    const promotable = () => {
                      const current = state();
                      return user() && entry().mode === 'followup' && current?.session.status === 'running'
                        ? current.execution_id
                        : null;
                    };
                    return (
                      <li class="pending-input" data-pending-entry={id}>
                        <span class="pending-order" aria-hidden="true">
                          {index() + 1}
                        </span>
                        <span class="pending-mode">
                          <InputLead
                            source={entry().source}
                            mode={entry().mode}
                            agentName={props.agentName}
                            inline
                          />
                        </span>
                        <div class="pending-text" title={text()}>
                          {text()}
                        </div>
                        <Show when={promotable()}>
                          {(execution) => (
                            <Button
                              class="secondary-button pending-promote"
                              disabled={!props.enabled()}
                              title="在下一次接收输入时补充，不会中断当前生成或工具"
                              onClick={() =>
                                void props.command('session/promote', {
                                  branch_id: state()!.session.selected_branch_id,
                                  input_item_id: id,
                                  execution_id: execution(),
                                })
                              }
                            >
                              补充当前任务
                            </Button>
                          )}
                        </Show>
                        <Show when={user()}>
                          <IconButton
                            aria-label="撤回排队消息"
                            disabled={!props.withdrawalEnabled()}
                            onClick={() => void props.withdraw(id)}
                          >
                            <Icon name="close" />
                          </IconButton>
                        </Show>
                      </li>
                    );
                  }}
                </For>
              </ol>
            </ScrollArea>
          </Collapsible.Content>
        </Collapsible>
        <Show when={expanded() && error()}>{(message) => <p role="alert">{message()}</p>}</Show>
        <Show when={expanded() && cursor()}>
          <Button
            class="text-button"
            disabled={!props.binding.ready() || loading()}
            onClick={() => void more()}
          >
            更多待执行消息
          </Button>
        </Show>
      </section>
    </Show>
  );
}
