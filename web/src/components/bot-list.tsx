import { Button } from '@kobalte/core/button';
import { Show, type JSX } from 'solid-js';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import { ScrollArea } from './scroll-area';
import styles from './bot-list.module.css';

export function BotList(props: {
  onRefresh: () => void;
  refreshLabel: string;
  refreshing: boolean;
  createDisabled: boolean;
  onCreate: (opener: HTMLButtonElement) => void;
  children: JSX.Element;
}) {
  return (
    <ScrollArea role="navigation" id="bot-list" aria-label="Bot 列表">
      <div class={styles.heading}>
        <h2>Bot 列表</h2>
        <IconButton aria-label={props.refreshLabel} disabled={props.refreshing} onClick={props.onRefresh}>
          <Icon name="refresh" />
        </IconButton>
        <IconButton
          aria-label="新建 Bot"
          disabled={props.createDisabled}
          onClick={(event) => props.onCreate(event.currentTarget)}
        >
          <Icon name="plus" />
        </IconButton>
      </div>
      {props.children}
    </ScrollArea>
  );
}

export function BotListRow(props: {
  id: string;
  name: string;
  selected: boolean;
  current: boolean;
  enabled: boolean;
  onOpen: () => void;
  status?: JSX.Element;
  children?: JSX.Element;
}) {
  return (
    <div>
      <div class="session-heading" classList={{ selected: props.selected }}>
        <Button
          class="session-row"
          classList={{ selected: props.selected }}
          type="button"
          data-bot={props.id}
          aria-current={props.current ? 'true' : undefined}
          title={props.name}
          onClick={props.onOpen}
        >
          <span class="session-title" data-bot-name>
            {props.name}
          </span>
          <Show when={!props.enabled}>
            <span class="session-state" role="img" aria-label="已停用" title="已停用">
              <Icon name="stop" />
            </span>
          </Show>
          {props.status}
        </Button>
      </div>
      <Show when={props.children}>
        <div class={`${styles.sessions} session-list`} role="group" aria-label={`${props.name} 的会话`}>
          {props.children}
        </div>
      </Show>
    </div>
  );
}
