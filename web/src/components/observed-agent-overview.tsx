import { createMemo, For, Show, type Accessor, type JSX } from 'solid-js';
import { createDelayedLoading } from '../delayed-loading';
import type { MemberTreeData } from '../members';
import type { SessionSummary, TaskSummary } from '../session-wire';
import { AgentOverview, AgentTree } from './agent-overview';
import { TaskSummaries } from './task-summaries';
import type { Command } from './command-palette';
import { Icon } from './icon';
import { IconButton } from './icon-button';

export type ObservedAgentInfo = {
  session: Accessor<SessionSummary | undefined>;
  sessionId: Accessor<string | undefined>;
  tree: Accessor<MemberTreeData | undefined>;
  tasks: Accessor<readonly TaskSummary[] | undefined>;
  select: (id: string) => void;
  pin?: (id: string, name: string) => void;
  error?: Accessor<string>;
  refresh: () => Promise<void>;
  refreshing: Accessor<boolean>;
  resume?: Accessor<Pick<Command, 'run' | 'disabled'> | undefined>;
  extra?: (session: SessionSummary) => JSX.Element;
};

function phase(session: SessionSummary) {
  if (session.status === 'stopping') return '正在停止';
  if (session.status === 'idle') return '空闲';
  if (session.current_step?.body.kind === 'summary') return '正在压缩';
  return '运行中';
}
const noChildren: readonly string[] = [];

/** Presentation only: the selected route's existing observation owns all reads. */
export function ObservedAgentOverview(props: ObservedAgentInfo) {
  const sessionId = () => props.sessionId() ?? null;
  const loading = createDelayedLoading(() => sessionId() !== null && !props.session());
  const status = createMemo(() => {
    const session = props.session();
    return (
      session && {
        name: session.name,
        phase: phase(session),
        busy: session.status !== 'idle',
        usage: session.usage,
        queued: session.queued,
        failed: session.last_result?.kind === 'failed',
      }
    );
  });
  const resume = () => {
    const current = status();
    return current && !current.busy && current.queued > 0 ? props.resume?.() : undefined;
  };
  return (
    <AgentOverview
      sessionId={sessionId()}
      status={status()}
      loading={loading()}
      refresh={
        <IconButton
          class="icon-button"
          aria-label="刷新状态"
          tooltip="刷新状态"
          disabled={props.refreshing()}
          onClick={() => void props.refresh()}
        >
          <Icon name="refresh" />
        </IconButton>
      }
      resume={
        <Show when={resume()}>
          {(action) => (
            <IconButton
              class="icon-button"
              disabled={action().disabled}
              onClick={() => action().run()}
              aria-label="继续待执行输入"
              tooltip="继续待执行输入"
            >
              <Icon name="right" />
            </IconButton>
          )}
        </Show>
      }
    >
      <Show when={props.error?.()}>
        {(error) => (
          <p class="resource-error" role="alert">
            {error()}
          </p>
        )}
      </Show>
      <Show when={props.tree()}>
        {(tree) => (
          <section aria-label="协作成员">
            <For each={tree().roots}>
              {(id) => (
                <AgentTree
                  id={id}
                  viewed={sessionId}
                  read={(id) => {
                    const member = tree().byId.get(id);
                    return (
                      member && {
                        name: member.title || member.name,
                        parent_id: member.parent_id,
                        phase: phase(member),
                      }
                    );
                  }}
                  children={(id) => tree().children.get(id) ?? noChildren}
                  open={props.select}
                  pin={props.pin}
                />
              )}
            </For>
          </section>
        )}
      </Show>
      <Show when={props.extra && props.session()}>{(session) => props.extra?.(session())}</Show>
      <Show when={props.tasks()?.length ? props.tasks() : undefined}>
        {(tasks) => <TaskSummaries tasks={tasks} />}
      </Show>
    </AgentOverview>
  );
}
