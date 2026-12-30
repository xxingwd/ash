import { createResource, Show, type JSX } from 'solid-js';
import { Popover } from '@kobalte/core/popover';
import { Button } from '@kobalte/core/button';
import { copyText } from '../clipboard';
import type { SessionSummary } from '../session-wire';
import styles from './conversation-header.module.css';
import { SidebarToggle } from './sidebar-toggle';

/** Shared header chrome; the conversation supplies its title and available actions. */
export function ConversationHeaderFrame(props: {
  shell?: boolean;
  sidePanel?: boolean;
  project?: string;
  directory?: string;
  verifyWorktree: () => Promise<null>;
  worktree?: SessionSummary['worktree'];
  title: string;
  projectId?: string;
  titleId?: string;
  children?: JSX.Element;
}) {
  return (
    <header class="conversation-header" data-tauri-drag-region="deep">
      <Show when={props.shell !== false}>
        <SidebarToggle side="left" />
      </Show>
      <div class="conversation-heading">
        <Show
          when={props.worktree?.directory}
          keyed
          fallback={
            <span id={props.projectId} class="header-project" title={props.directory || ''}>
              {props.project}
            </span>
          }
        >
          {(directory) => (
            <Popover placement="bottom-start" gutter={4}>
              <Popover.Trigger
                id={props.projectId}
                class={styles.trigger}
                title={directory}
                aria-label={`工作树 ${props.worktree?.branch}`}
              >
                {props.worktree?.branch}
              </Popover.Trigger>
              <Popover.Portal>
                <Popover.Content class="picker-menu" aria-label="当前工作树">
                  <div class={styles.info}>
                    <strong>
                      {props.project} · {props.worktree?.branch}
                    </strong>
                    <span>{directory}</span>
                    <WorktreeCheck verify={props.verifyWorktree} />
                    <Button class="text-button" onClick={() => void copyText(directory)}>
                      复制工作树路径
                    </Button>
                  </div>
                </Popover.Content>
              </Popover.Portal>
            </Popover>
          )}
        </Show>
        <span class="header-separator" aria-hidden="true">
          /
        </span>
        <h1 id={props.titleId} class="conversation-title" title={props.title}>
          {props.title}
        </h1>
      </div>
      {props.children}
      <Show when={props.shell !== false}>
        <SidebarToggle side="right" disabled={!props.sidePanel} />
      </Show>
    </header>
  );
}

function WorktreeCheck(props: { verify: () => Promise<null> }) {
  const [status, { refetch }] = createResource(props.verify);
  return (
    <Show
      when={status.error}
      fallback={<span role="status">{status.loading ? '正在检查工作树…' : '目录和分支匹配'}</span>}
    >
      <span role="alert" class="form-error">
        {String(status.error)}
      </span>
      <Button class="text-button" onClick={() => void refetch()}>
        重新检查
      </Button>
    </Show>
  );
}
